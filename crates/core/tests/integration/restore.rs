use std::{fs, path::PathBuf, str::FromStr};

#[cfg(not(windows))]
use std::os::unix::fs::MetadataExt;

use anyhow::Result;
use pretty_assertions::assert_eq;
use rstest::rstest;
use tempfile::tempdir;

use rustic_core::{
    BackupOptions, LocalDestination, LsOptions, RestoreOptions, repofile::SnapshotFile,
};

use super::{RepoOpen, TestSource, set_up_repo, tar_gz_testdata};

#[rstest]
fn test_restore_preserves_readonly_files_and_nested_directory_times(
    set_up_repo: Result<RepoOpen>,
) -> Result<()> {
    let source_dir = tempdir()?;
    let nested = source_dir.path().join("nested");
    fs::create_dir(&nested)?;
    let file = nested.join("readonly.txt");
    fs::write(&file, b"saved contents")?;
    fs::write(source_dir.path().join("writable.txt"), b"writable")?;
    let file_permissions = fs::metadata(&file)?.permissions();
    let directory_permissions = fs::metadata(&nested)?.permissions();
    let time = filetime::FileTime::from_unix_time(1_700_000_000, 120_000_000);
    filetime::set_file_mtime(&file, time)?;
    filetime::set_file_mtime(&nested, time)?;
    for path in [&file, &nested] {
        let mut permissions = fs::metadata(path)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions)?;
    }

    let source = TestSource::new(source_dir);
    let repo = set_up_repo?.to_indexed_ids()?;
    let opts = BackupOptions::default().as_path(PathBuf::from("test"));
    let snapshot = repo.backup(&opts, &source.path_list(), SnapshotFile::default())?;
    #[cfg(windows)]
    let snapshots = {
        fs::set_permissions(&nested, directory_permissions.clone())?;
        fs::set_permissions(&file, file_permissions.clone())?;
        fs::write(&file, b"replacement with a different length")?;
        let later_time = filetime::FileTime::from_unix_time(1_700_000_123, 340_000_000);
        filetime::set_file_mtime(&file, later_time)?;
        filetime::set_file_mtime(&nested, later_time)?;
        let writable = repo.backup(&opts, &source.path_list(), SnapshotFile::default())?;
        [
            (snapshot.clone(), b"saved contents".as_slice(), true, time),
            (snapshot, b"saved contents".as_slice(), true, time),
            (
                writable,
                b"replacement with a different length".as_slice(),
                false,
                later_time,
            ),
        ]
    };
    #[cfg(not(windows))]
    let snapshots = [(snapshot, b"saved contents".as_slice(), true, time)];
    let repo = repo.to_indexed()?;
    let restored = tempdir()?;
    let destination = LocalDestination::new(restored.path().to_str().unwrap(), true, false)?;
    let options = RestoreOptions::default()
        .no_ownership(true)
        .fail_on_metadata_error(true);

    let restored_root = restored.path().join("test");
    let restored_directory = restored_root.join("nested");
    let restored_file = restored_directory.join("readonly.txt");
    for (snapshot, contents, readonly, time) in snapshots {
        let node = repo.node_from_snapshot_path(&snapshot.id.to_string(), |_| true)?;
        let ls = repo.ls(&node, &LsOptions::default())?;
        let plan = repo.prepare_restore(&options, ls.clone(), &destination, false)?;
        repo.restore(plan, &options, ls, &destination)?;

        let directory_metadata = fs::metadata(&restored_directory)?;
        let file_metadata = fs::metadata(&restored_file)?;
        assert_eq!(fs::read(&restored_file)?, contents);
        assert_eq!(directory_metadata.permissions().readonly(), readonly);
        assert_eq!(file_metadata.permissions().readonly(), readonly);
        assert_eq!(
            filetime::FileTime::from_last_modification_time(&directory_metadata),
            time
        );
        assert_eq!(
            filetime::FileTime::from_last_modification_time(&file_metadata),
            time
        );
        assert_eq!(fs::read(restored_root.join("writable.txt"))?, b"writable");
        assert!(
            !fs::metadata(restored_root.join("writable.txt"))?
                .permissions()
                .readonly()
        );
    }

    fs::set_permissions(&nested, directory_permissions.clone())?;
    fs::set_permissions(&file, file_permissions.clone())?;
    fs::set_permissions(&restored_directory, directory_permissions)?;
    fs::set_permissions(&restored_file, file_permissions)?;
    Ok(())
}

#[rstest]
#[cfg(not(windows))]
fn test_restore_preserves_hardlinks(
    tar_gz_testdata: Result<TestSource>,
    set_up_repo: Result<RepoOpen>,
) -> Result<()> {
    let (source, repo) = (tar_gz_testdata?, set_up_repo?.to_indexed_ids()?);

    let opts = BackupOptions::default().as_path(PathBuf::from_str("test")?);
    let _snapshot = repo.backup(&opts, &source.path_list(), SnapshotFile::default())?;

    let repo = repo.to_indexed()?;
    let node = repo.node_from_snapshot_path("latest", |_| true)?;
    let ls_opts = LsOptions::default();
    let ls = repo.ls(&node, &ls_opts)?;

    let restore_dir = tempdir()?;
    let dest = LocalDestination::new(
        restore_dir
            .path()
            .to_str()
            .expect("restore path is valid utf-8"),
        true,
        !node.is_dir(),
    )?;
    let restore_opts = RestoreOptions::default();
    let plan = repo.prepare_restore(&restore_opts, ls.clone(), &dest, false)?;
    repo.restore(plan, &restore_opts, ls, &dest)?;

    let hardlink = restore_dir.path().join("test/0/tests/testfile-hardlink");
    let linked = restore_dir.path().join("test/0/tests/testfile");
    let symlink = restore_dir.path().join("test/0/tests/testfile-symlink");

    let hardlink_meta = fs::metadata(&hardlink)?;
    let linked_meta = fs::metadata(&linked)?;
    assert_eq!(hardlink_meta.dev(), linked_meta.dev());
    assert_eq!(hardlink_meta.ino(), linked_meta.ino());
    assert_eq!(hardlink_meta.nlink(), 2);
    assert_eq!(linked_meta.nlink(), 2);
    assert_eq!(fs::read_to_string(&hardlink)?, fs::read_to_string(&linked)?);
    assert_eq!(fs::read_link(&symlink)?, PathBuf::from("testfile"));

    Ok(())
}
