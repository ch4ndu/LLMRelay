use super::Store;
use std::{fs, io::Write, path::Path, sync::OnceLock};

/// Cache only the closed, empty database. Each fixture owns its file and connections.
pub(super) fn open(path: &Path) -> anyhow::Result<Store> {
    static EMPTY: OnceLock<Vec<u8>> = OnceLock::new();
    let bytes = EMPTY.get_or_init(|| {
        let seed = path.with_file_name("seed.sqlite3");
        drop(Store::open(&seed).unwrap());
        // The last connection must checkpoint the WAL before we copy the main file.
        assert!(!seed.with_extension("sqlite3-wal").try_exists().unwrap());
        let bytes = fs::read(&seed).unwrap();
        fs::remove_file(seed).unwrap();
        bytes
    });
    fs::File::create_new(path)?.write_all(bytes)?;

    // Each database needs its own restore identity, even when copied from the seed.
    let updated = rusqlite::Connection::open(path)?.execute(
        "UPDATE conversation_runtime SET restore_epoch=lower(hex(randomblob(16))) WHERE singleton=1",
        [],
    )?;
    assert_eq!(updated, 1);
    Store::open(path)
}
