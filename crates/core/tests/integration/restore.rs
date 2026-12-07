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

#[cfg(windows)]
#[rstest]
#[case::readonly_failed_open(true, true)]
#[case::readonly_contents_replaced(true, false)]
#[case::writable_control(false, true)]
fn test_restore_without_saved_mode_preserves_destination_readonly(
    set_up_repo: Result<RepoOpen>,
    #[case] readonly: bool,
    #[case] deny_write_open: bool,
) -> Result<()> {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

    use rustic_core::{CommandInput, PathList};

    let repo = set_up_repo?.to_indexed_ids()?;
    let options = BackupOptions::default()
        .stdin_filename("stream.txt")
        .stdin_command("cmd /D /C echo stdin replacement".parse::<CommandInput>()?);
    let snapshot = repo.backup(
        &options,
        &PathList::from_string("-")?,
        SnapshotFile::default(),
    )?;
    let repo = repo.to_indexed()?;
    let file_node =
        repo.node_from_snapshot_path(&format!("{}:stream.txt", snapshot.id), |_| true)?;
    assert_eq!(file_node.meta.mode, None);

    let restored = tempdir()?;
    let file = restored.path().join("stream.txt");
    fs::write(&file, b"old")?;
    let original_permissions = fs::metadata(&file)?.permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(readonly);
    fs::set_permissions(&file, permissions)?;
    let destination = LocalDestination::new(restored.path().to_str().unwrap(), true, false)?;
    let options = RestoreOptions::default()
        .no_ownership(true)
        .fail_on_metadata_error(true);
    let node = repo.node_from_snapshot_path(&snapshot.id.to_string(), |_| true)?;
    let ls = repo.ls(&node, &LsOptions::default())?;

    if deny_write_open {
        // Deny content writes, but allow attribute updates, to exercise rollback after clearing readonly.
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_SHARE_DELETE: u32 = 0x4;
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(&file)?;
        let plan = repo.prepare_restore(&options, ls.clone(), &destination, false)?;
        assert!(
            repo.restore(plan, &options, ls.clone(), &destination)
                .is_err()
        );
        assert_eq!(fs::read(&file)?, b"old");
        assert_eq!(fs::metadata(&file)?.permissions().readonly(), readonly);
        drop(blocker);
    }

    let plan = repo.prepare_restore(&options, ls.clone(), &destination, false)?;
    repo.restore(plan, &options, ls, &destination)?;
    assert_eq!(fs::read(&file)?, b"stdin replacement\r\n");
    assert_eq!(fs::metadata(&file)?.permissions().readonly(), readonly);

    fs::set_permissions(file, original_permissions)?;
    Ok(())
}

#[cfg(windows)]
#[rstest]
fn test_restore_parallel_chunks_preserves_readonly(set_up_repo: Result<RepoOpen>) -> Result<()> {
    use std::num::NonZeroUsize;

    use rustic_core::{CommandInput, PathList};

    let source_dir = tempdir()?;
    let file = source_dir.path().join("readonly.bin");
    let mut state = 0_u64;
    let contents: Vec<u8> = (0..16 * 1024 * 1024)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            b'a' + state.to_le_bytes()[7] % 26
        })
        .collect();
    fs::write(&file, &contents)?;
    let repo = set_up_repo?.to_indexed_ids()?;
    let options = BackupOptions::default()
        .stdin_filename("readonly.bin")
        .stdin_command(CommandInput::from(vec![
            "cmd".into(),
            "/D".into(),
            "/C".into(),
            "type".into(),
            file.to_str().unwrap().into(),
        ]));
    let snapshot = repo.backup(
        &options,
        &PathList::from_string("-")?,
        SnapshotFile::default(),
    )?;
    let repo = repo.to_indexed()?;
    let file_node =
        repo.node_from_snapshot_path(&format!("{}:readonly.bin", snapshot.id), |_| true)?;
    assert_eq!(file_node.meta.mode, None);
    assert!(file_node.content.as_ref().unwrap().len() > 1);

    let restored = tempdir()?;
    let restored_file = restored.path().join("readonly.bin");
    fs::write(&restored_file, b"old")?;
    let original_permissions = fs::metadata(&restored_file)?.permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&restored_file, readonly)?;
    let destination = LocalDestination::new(restored.path().to_str().unwrap(), true, false)?;
    let options = RestoreOptions::default()
        .no_ownership(true)
        .fail_on_metadata_error(true)
        .reader_threads(NonZeroUsize::new(4).unwrap());
    let node = repo.node_from_snapshot_path(&snapshot.id.to_string(), |_| true)?;
    let ls = repo.ls(&node, &LsOptions::default())?;
    let plan = repo.prepare_restore(&options, ls.clone(), &destination, false)?;
    repo.restore(plan, &options, ls, &destination)?;
    assert_eq!(fs::read(&restored_file)?, contents);
    assert!(fs::metadata(&restored_file)?.permissions().readonly());

    fs::set_permissions(restored_file, original_permissions)?;
    Ok(())
}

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
