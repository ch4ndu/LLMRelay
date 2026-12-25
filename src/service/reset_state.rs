use super::inventory::{self, Summary};
use super::*;
use anyhow::ensure;
use rusqlite::{ffi, Connection};

const IMAGE_LIMIT: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
}

impl From<&fs::Metadata> for Identity {
    fn from(file: &fs::Metadata) -> Self {
        Self {
            device: file.dev(),
            inode: file.ino(),
        }
    }
}

impl Identity {
    pub(super) fn restored(device: u64, inode: u64) -> Self {
        Self { device, inode }
    }
}

#[derive(Serialize)]
pub(super) struct Database {
    pub state: &'static str,
    pub schema: Option<u32>,
    pub identity: Option<Identity>,
    pub committed_wal_bytes: Option<u64>,
    pub seal: Option<String>,
    pub summary: Option<Summary>,
}

impl Database {
    pub fn inspect(paths: &InstancePaths, deadline: Instant) -> Self {
        read_database(paths, deadline, true).unwrap_or(Self {
            state: "unavailable",
            schema: None,
            identity: None,
            committed_wal_bytes: None,
            seal: None,
            summary: None,
        })
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Stamp {
    identity: Identity,
    length: u64,
    changed: (i64, i64),
}

pub(super) fn stamp(path: &Path) -> Result<Option<Stamp>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    verify_metadata(&metadata, false, false)?;
    ensure!(
        metadata.nlink() == 1,
        "The workspace file has unexpected links."
    );
    Ok(Some(Stamp {
        identity: Identity::from(&metadata),
        length: metadata.len(),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    }))
}

pub(super) fn physical_database(paths: &InstancePaths, deadline: Instant) -> Result<Database> {
    read_database(paths, deadline, false)
}

fn read_database(paths: &InstancePaths, deadline: Instant, inventory: bool) -> Result<Database> {
    match fs::symlink_metadata(&paths.state) {
        Ok(metadata) => verify_metadata(&metadata, true, true)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if let Some(legacy) = stamp(&paths.state.join("agenticjira.sqlite3"))? {
        return Ok(Database {
            state: "incompatible",
            schema: None,
            identity: Some(legacy.identity),
            committed_wal_bytes: None,
            seal: None,
            summary: None,
        });
    }
    let main = &paths.database;
    let wal = main.with_extension("sqlite3-wal");
    let family = || -> Result<_> {
        ensure!(
            stamp(&main.with_extension("sqlite3-journal"))?.is_none(),
            "The workspace needs SQLite recovery."
        );
        Ok((stamp(main)?, stamp(&wal)?))
    };
    let before = family()?;
    let Some(file) = &before.0 else {
        ensure!(
            before.1.is_none()
                && stamp(&main.with_extension("sqlite3-shm"))?.is_none()
                && !paths.instance_file.try_exists()?,
            "The workspace database is missing."
        );
        return Ok(Database {
            state: "empty",
            schema: None,
            identity: None,
            committed_wal_bytes: Some(0),
            seal: None,
            summary: Some(Summary::default()),
        });
    };
    // Output can exceed the private WAL image budget. Only a fully checkpointed
    // database can be inspected directly without creating or reading sidecars.
    if file.length > IMAGE_LIMIT as u64 {
        ensure!(
            file.length <= 12 * 1024 * 1024 * 1024
                && before.1.as_ref().is_none_or(|w| w.length == 0),
            "Close the service and finish checkpointing the large database before review."
        );
        let (schema, application) = startup_schema(paths)?;
        crate::store::require_schema_version(schema.into(), application.into())?;
        let mut input = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(main)?;
        ensure!(
            Identity::from(&input.metadata()?) == file.identity,
            "Database identity changed."
        );
        let mut digest = Sha256::new();
        digest.update(file.length.to_be_bytes());
        let mut block = vec![0; 1024 * 1024];
        let mut remaining = file.length;
        while remaining > 0 {
            ensure!(Instant::now() < deadline, "Workspace review timed out.");
            let n = block.len().min(remaining as usize);
            input.read_exact(&mut block[..n])?;
            digest.update(&block[..n]);
            remaining -= n as u64;
        }
        let summary = if inventory {
            let path = main
                .to_str()
                .context("Invalid database path.")?
                .replace('%', "%25")
                .replace('?', "%3f")
                .replace('#', "%23");
            let db = Connection::open_with_flags(
                format!("file:{path}?immutable=1"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI
                    | rusqlite::OpenFlags::from_bits_retain(ffi::SQLITE_OPEN_NOFOLLOW),
            )?;
            Some(bounded_summary(db, paths, deadline)?)
        } else {
            None
        };
        ensure!(before == family()?, "The database changed during review.");
        return Ok(Database {
            state: "compatible",
            schema: Some(schema),
            identity: Some(file.identity),
            committed_wal_bytes: Some(0),
            seal: Some(hex::encode(digest.finalize())),
            summary,
        });
    }
    let mut image = read_owned_optional(main, IMAGE_LIMIT as u64, false)?
        .context("The database moved during review.")?;
    let log =
        read_owned_optional(&wal, (IMAGE_LIMIT - image.len()) as u64, false)?.unwrap_or_default();
    ensure!(before == family()?, "The database changed during review.");
    ensure!(
        image.starts_with(b"SQLite format 3\0") && image.len() >= 100,
        "Invalid database header."
    );
    let (seal, committed_wal_bytes) =
        database_seal(&mut image, &log, before.1.map(|s| s.identity), deadline)?;
    let schema = word(&image, 60);
    let compatible = i64::from(schema) == crate::store::CURRENT_SCHEMA_VERSION
        && i64::from(word(&image, 68)) == crate::store::APPLICATION_ID;
    let summary = if compatible && inventory {
        Some(read_summary(&mut image, paths, deadline)?)
    } else {
        None
    };
    Ok(Database {
        state: if compatible {
            "compatible"
        } else {
            "incompatible"
        },
        schema: Some(schema),
        identity: Some(file.identity),
        committed_wal_bytes: Some(committed_wal_bytes),
        seal: Some(seal),
        summary,
    })
}

// All offsets are inside fixed-size headers or complete checksum pairs.
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn checksum(bytes: &[u8], little: bool, sums: &mut [u32; 2]) {
    let decode = |n: u32| if little { n.swap_bytes() } else { n };
    for pair in bytes.chunks_exact(8) {
        sums[0] = sums[0]
            .wrapping_add(decode(word(pair, 0)))
            .wrapping_add(sums[1]);
        sums[1] = sums[1]
            .wrapping_add(decode(word(pair, 4)))
            .wrapping_add(sums[0]);
    }
}

fn wal_header(image: &[u8], log: &[u8]) -> Result<(usize, bool, [u32; 2])> {
    ensure!(
        log.len() >= 32 && word(log, 4) == 3007000,
        "Unknown WAL header."
    );
    let magic = word(log, 0);
    let little = magic == 0x377f0682;
    ensure!(little || magic == 0x377f0683, "Unknown WAL format.");
    let page = word(log, 8) as usize;
    let page_code = u16::from_be_bytes([image[16], image[17]]);
    ensure!(
        (512..=65536).contains(&page)
            && page.is_power_of_two()
            && page
                == if page_code == 1 {
                    65536
                } else {
                    usize::from(page_code)
                },
        "Inconsistent WAL page size."
    );
    let mut sums = [0, 0];
    checksum(&log[..24], little, &mut sums);
    ensure!(
        sums == [word(log, 24), word(log, 28)],
        "Invalid WAL header."
    );
    Ok((page, little, sums))
}

fn check_frame(frame: &[u8], little: bool, sums: &mut [u32; 2]) -> Result<()> {
    checksum(&frame[..8], little, sums);
    checksum(&frame[24..], little, sums);
    ensure!(
        word(frame, 0) > 0 && *sums == [word(frame, 16), word(frame, 20)],
        "Incomplete WAL frame."
    );
    Ok(())
}

// Startup needs only the last committed page-one header. Leave a torn
// trailing frame for SQLite and keep destructive review strictly bounded.
pub(super) fn startup_schema(paths: &InstancePaths) -> Result<(u32, u32)> {
    let main = &paths.database;
    let wal = main.with_extension("sqlite3-wal");
    let family = || -> Result<_> {
        ensure!(
            stamp(&main.with_extension("sqlite3-journal"))?.is_none(),
            "Cannot verify the workspace while a rollback journal is present."
        );
        stamp(&main.with_extension("sqlite3-shm"))?;
        Ok((stamp(main)?, stamp(&wal)?))
    };
    let before = family()?;
    let open = |path: &Path, expected: &Stamp| -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        ensure!(
            Identity::from(&file.metadata()?) == expected.identity,
            "The database changed during startup."
        );
        Ok(file)
    };
    let mut header = [0; 100];
    open(main, before.0.as_ref().context("Missing database.")?)?.read_exact(&mut header)?;
    ensure!(
        header.starts_with(b"SQLite format 3\0"),
        "Invalid database header."
    );
    let mut committed = (word(&header, 60), word(&header, 68));
    if let Some(log) = before.1.as_ref().filter(|s| s.length > 0) {
        ensure!(log.length >= 32, "Incomplete WAL header.");
        let mut file = open(&wal, log)?;
        let mut prefix = [0; 32];
        file.read_exact(&mut prefix)?;
        let (page, little, mut sums) = wal_header(&header, &prefix)?;
        let mut frame = vec![0; page + 24];
        let mut pending = committed;
        for _ in 0..(log.length - 32) / frame.len() as u64 {
            file.read_exact(&mut frame)?;
            if frame[8..16] != prefix[16..24] {
                break;
            }
            check_frame(&frame, little, &mut sums)?;
            if word(&frame, 0) == 1 {
                let page_one = &frame[24..];
                ensure!(
                    page_one[..18] == header[..18],
                    "Invalid WAL database header."
                );
                pending = (word(page_one, 60), word(page_one, 68));
            }
            if word(&frame, 4) != 0 {
                committed = pending;
            }
        }
    }
    ensure!(before == family()?, "The database changed during startup.");
    Ok(committed)
}

// SQLite may reuse a WAL without truncating it. Only frames in this salt
// generation through the last checksummed commit belong to the snapshot.
fn database_seal(
    image: &mut Vec<u8>,
    log: &[u8],
    wal_identity: Option<Identity>,
    deadline: Instant,
) -> Result<(String, u64)> {
    let mut digest = Sha256::new();
    digest.update((image.len() as u64).to_be_bytes());
    digest.update(&*image);
    if log.is_empty() {
        return Ok((hex::encode(digest.finalize()), 0));
    }
    let (page, little, mut sums) = wal_header(image, log)?;
    let stride = page + 24;
    ensure!((log.len() - 32) % stride == 0, "Incomplete WAL frame.");
    let mut end = 0;
    let mut pages = 0;
    for (index, frame) in log[32..].chunks_exact(stride).enumerate() {
        ensure!(Instant::now() < deadline, "Workspace review timed out.");
        if frame[8..16] != log[16..24] {
            break;
        }
        check_frame(frame, little, &mut sums)?;
        if word(frame, 4) != 0 {
            end = (index + 1) * stride;
            pages = word(frame, 4) as usize;
        }
    }
    if end != 0 {
        ensure!(
            pages <= IMAGE_LIMIT / page,
            "Workspace snapshot is too large."
        );
        digest.update(serde_json::to_vec(&wal_identity)?);
        digest.update(&log[..32 + end]);
        image.resize(pages * page, 0);
        for frame in log[32..32 + end].chunks_exact(stride) {
            let number = word(frame, 0) as usize;
            if number <= pages {
                image[(number - 1) * page..number * page].copy_from_slice(&frame[24..]);
            }
        }
    }
    let bytes = if end == 0 { 0 } else { (32 + end) as u64 };
    Ok((hex::encode(digest.finalize()), bytes))
}

fn read_summary(image: &mut [u8], paths: &InstancePaths, deadline: Instant) -> Result<Summary> {
    // The private image already contains the committed WAL. SQLite's memory
    // pager needs rollback format and must never open the live sidecars.
    image[18..20].fill(1);
    let db = Connection::open_in_memory()?;
    let length = i64::try_from(image.len())?;
    // SAFETY: SQLite borrows the exclusive buffer read-only without ownership
    // or resizing. All statements and the connection drop before image returns.
    let result = unsafe {
        ffi::sqlite3_deserialize(
            db.handle(),
            c"main".as_ptr(),
            image.as_mut_ptr(),
            length,
            length,
            ffi::SQLITE_DESERIALIZE_READONLY,
        )
    };
    ensure!(
        result == ffi::SQLITE_OK,
        "Cannot inspect this database image."
    );
    bounded_summary(db, paths, deadline)
}

fn bounded_summary(db: Connection, paths: &InstancePaths, deadline: Instant) -> Result<Summary> {
    // The bound also covers a long sort or join before SQLite yields a row.
    unsafe extern "C" fn expired(context: *mut libc::c_void) -> libc::c_int {
        // SAFETY: the caller supplies a live Instant for this connection.
        i32::from(Instant::now() >= unsafe { *context.cast::<Instant>() })
    }
    // SAFETY: the connection stays on this thread and closes before deadline
    // goes out of scope. The callback reads the deadline and cannot reenter SQLite.
    unsafe {
        ffi::sqlite3_progress_handler(
            db.handle(),
            10_000,
            Some(expired),
            std::ptr::from_ref(&deadline).cast_mut().cast(),
        );
    }
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    crate::store::require_current_schema(&db)?;
    inventory::read_summary(&db, paths, deadline)
}
