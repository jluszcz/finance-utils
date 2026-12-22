//! Opening, locking, migrating and copying an application's SQLite database.
//!
//! A schema is a frozen baseline at version 1 and a chain of arms above it.
//! A fresh database takes the baseline, the seed, and then the whole chain --
//! the same SQL, in the same order, that an existing database takes the tail
//! of -- so a test suite that builds its databases through
//! [`open_in_memory`] replays the chain on every run.

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::ops::Deref;
use std::path::{Path, PathBuf};

#[doc(hidden)]
pub use rusqlite as __rusqlite;

/// A row id type for one table: `row_id!(AccountId, "account")`. Every id
/// being an `i64` would let any of them pass where any other belongs, and a
/// fresh table's first row is id 1 in all of them, so a mix-up returns a
/// plausible row rather than failing.
///
/// Binds and reads as its integer, and displays as the bare number so it reads
/// the same in an error as in the database. Expands to `rusqlite` through
/// this module, so the caller's own code never names it.
#[macro_export]
macro_rules! row_id {
    ($name:ident, $table:literal) => {
        #[doc = concat!("A `", $table, "` row id.")]
        #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub struct $name(pub i64);

        impl $crate::sqlite::__rusqlite::ToSql for $name {
            fn to_sql(
                &self,
            ) -> $crate::sqlite::__rusqlite::Result<
                $crate::sqlite::__rusqlite::types::ToSqlOutput<'_>,
            > {
                Ok($crate::sqlite::__rusqlite::types::ToSqlOutput::from(self.0))
            }
        }

        impl $crate::sqlite::__rusqlite::types::FromSql for $name {
            fn column_result(
                value: $crate::sqlite::__rusqlite::types::ValueRef<'_>,
            ) -> $crate::sqlite::__rusqlite::types::FromSqlResult<Self> {
                <i64 as $crate::sqlite::__rusqlite::types::FromSql>::column_result(value).map($name)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

/// One edit to the schema, and the version it leaves a database at.
///
/// An arm names the schema as it stood when the arm was written, and must
/// survive replaying against an empty database, which is what a fresh
/// install is. A change of meaning with no change of shape is an arm with a
/// `data` half and empty `sql`.
#[derive(Clone, Copy)]
pub struct Migration {
    /// The version this arm leaves the database at: its position in the
    /// chain plus two. [`Schema::check_versions`] holds the two together.
    pub version: i64,
    /// Run as a batch, so several statements separated by `;` are fine.
    pub sql: &'static str,
    /// Run after `sql`, inside the same transaction: the column a data half
    /// writes to does not exist until its own `sql` has made room.
    pub data: Option<fn(&Connection) -> Result<()>>,
}

/// An application's schema: everything [`migrate`] needs to bring a database
/// from any version this build understands to the head.
#[derive(Clone, Copy)]
pub struct Schema<'a> {
    /// The schema at version 1. Never edited to describe a change: editing
    /// it would give a fresh database a schema no existing one can reach.
    pub baseline: &'a str,
    /// Rows a database being created starts with, written against the
    /// version-1 schema, so it runs before any arm. Empty for none.
    pub seed: &'a str,
    /// Every change since version 1, in order. The head is one plus its
    /// length, so appending an arm is the whole change.
    pub chain: &'a [Migration],
    /// What else the owner can do with a database this build will not
    /// migrate, after "open it with the build that wrote it" or "restore the
    /// most recent backup": `delete the file and re-run the import`.
    pub remedy: Option<&'a str>,
}

impl Schema<'_> {
    /// The version this schema's chain leaves a database at.
    pub const fn head(&self) -> i64 {
        1 + self.chain.len() as i64
    }

    /// Fail naming the first arm whose declared version is not the one its
    /// position gives it, for an application's own test of its chain.
    pub fn check_versions(&self) -> Result<()> {
        for (index, arm) in self.chain.iter().enumerate() {
            let expected = index as i64 + 2;
            anyhow::ensure!(
                arm.version == expected,
                "the arm at index {index} declares version {}, not {expected}",
                arm.version
            );
        }
        Ok(())
    }
}

/// Open (creating if needed) the database at `path`, creating its parent
/// directory if missing, and bring it up to `schema`'s head with foreign keys
/// enforced and the journal in WAL mode.
///
/// A database it creates is readable only by its owner. An existing one keeps
/// its permissions.
pub fn open(path: &Path, schema: &Schema) -> Result<Connection> {
    create_parent(path)?;
    create_private(path).with_context(|| format!("creating database at {}", path.display()))?;
    let conn = Connection::open(path)
        .with_context(|| format!("opening database at {}", path.display()))?;
    prepare(&conn, schema).with_context(|| format!("preparing database at {}", path.display()))?;
    Ok(conn)
}

/// [`open`], in memory: what every test's database is built through, so each
/// one replays the whole chain.
pub fn open_in_memory(schema: &Schema) -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    prepare(&conn, schema)?;
    Ok(conn)
}

/// A connection no other instance of the application shares: what an
/// application whose session holds rows in memory keeps in place of a bare
/// [`Connection`], which it dereferences to.
///
/// SQLite's own locking keeps the file consistent, but not the session: a TUI
/// writes on the strength of what it has read, so two running against one
/// file each overwrite what the other wrote, and a migration run by the
/// second would change the schema under the first.
#[derive(Debug)]
pub struct Exclusive {
    // Fields drop in declaration order, so the connection has closed by the
    // time the lock is released.
    conn: Connection,
    /// Held, never read: the open file *is* the lock, and dropping it is the
    /// release. `None` in memory, where nothing else can reach the database.
    _lock: Option<File>,
}

impl Exclusive {
    /// [`open`] the database at `path`, refusing if another instance already
    /// holds it. `app` is the application's name as the refusal gives it.
    ///
    /// The lock is taken before SQLite opens anything, so a refused run
    /// migrates nothing. It is on a hidden file beside the database,
    /// `.app.db.lock` for `app.db`, rather than on the database itself:
    /// SQLite takes POSIX locks on that file, and those are dropped when
    /// *any* descriptor the process holds on it closes, so a second handle
    /// opened here would silently release SQLite's. The lock is the kernel's,
    /// so a crashed run releases it with its process and the file left behind
    /// is inert. It is keyed on the resolved path, so a symlink to the
    /// database shares its lock.
    ///
    /// [`snapshot`] takes no lock, so a backup or a scratch copy can be made
    /// while the database is held.
    pub fn open(path: &Path, schema: &Schema, app: &str) -> Result<Self> {
        let lock = lock(path, app)?;
        Ok(Self {
            conn: open(path, schema)?,
            _lock: Some(lock),
        })
    }

    /// [`open_in_memory`], which takes no lock.
    pub fn open_in_memory(schema: &Schema) -> Result<Self> {
        Ok(Self {
            conn: open_in_memory(schema)?,
            _lock: None,
        })
    }
}

impl Deref for Exclusive {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

fn lock(path: &Path, app: &str) -> Result<File> {
    create_parent(path)?;
    let lock_path = lock_path(&resolved(path))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => anyhow::bail!(
            "{} is already open -- quit the other instance of {app} first",
            path.display()
        ),
        Err(TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking {}", lock_path.display()))
        }
    }
}

/// The lock file guarding the database at `path`. The leading dot keeps it
/// out of sight in a file browser.
fn lock_path(path: &Path) -> Result<PathBuf> {
    let file_name = path
        .file_name()
        .with_context(|| format!("{} names no file", path.display()))?;
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(".lock");
    Ok(path.with_file_name(name))
}

/// `path` with every symlink resolved, so two spellings of one database -- a
/// symlinked file, or a directory reached through a link -- take one lock
/// rather than one each. A file not yet created resolves through its
/// directory, which must exist.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let dir = parent(path).unwrap_or(Path::new("."));
    match (std::fs::canonicalize(dir), path.file_name()) {
        (Ok(dir), Some(name)) => dir.join(name),
        _ => path.to_path_buf(),
    }
}

/// The directory `path` names, or `None` for a bare file name.
fn parent(path: &Path) -> Option<&Path> {
    path.parent().filter(|d| !d.as_os_str().is_empty())
}

fn create_parent(path: &Path) -> Result<()> {
    if let Some(dir) = parent(path) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    Ok(())
}

/// Create an empty file at `path` with mode 0600, unless something is there.
///
/// SQLite would create the database under the umask, which usually lets every
/// user read it. It treats an empty file as a new database, and gives the WAL
/// and shared-memory files the database's own mode. `create_new` also means an
/// existing database is never opened here: closing a second descriptor on one
/// would drop SQLite's POSIX locks.
#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn create_private(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

fn prepare(conn: &Connection, schema: &Schema) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch("PRAGMA journal_mode=WAL;")?;
    migrate(conn, schema)
}

/// Run `f` inside one transaction on `conn`, committing only if it returns
/// `Ok`; an error or a panic rolls back. The transaction belongs to the
/// connection, so a write made through any other handle on `conn` while `f`
/// runs is inside it too.
///
/// Not reentrant: SQLite refuses to begin a transaction inside another, so
/// nothing reachable from `f` may call this on the same connection.
pub fn transaction<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = conn.unchecked_transaction()?;
    let value = f(&tx)?;
    tx.commit()?;
    Ok(value)
}

/// Whether a row has been inserted, updated or deleted through `conn` since it
/// was opened: what `report::write_if_enabled` asks before rewriting a page.
///
/// SQLite's counter starts at zero on every open, so a change made by another
/// process, or by an earlier run, is invisible here. It counts rows, not
/// statements: a migration that only alters a table reads as no change, while
/// one that inserts a row, or a new database's seed, reads as one.
pub fn wrote_rows(conn: &Connection) -> bool {
    conn.total_changes() > 0
}

/// Copy the database at `src` to `dest`, which must not exist yet: what
/// `backup` and `scratch::copy` take as their snapshot.
///
/// `VACUUM INTO` reads one consistent snapshot, WAL included, while another
/// connection has the file open. `src` is opened without the create flag, so
/// a wrong path is an error rather than an empty database copied as though it
/// were the real one, and without [`migrate`], so a copy keeps the version
/// the original has.
pub fn snapshot(src: &Path, dest: &Path) -> Result<()> {
    let dest = dest
        .to_str()
        .with_context(|| format!("{} is not valid UTF-8", dest.display()))?;
    let conn = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening database at {}", src.display()))?;
    conn.execute("VACUUM INTO ?1", [dest])
        .with_context(|| format!("snapshotting to {dest}"))?;
    Ok(())
}

/// Bring `conn` from whatever version it is at to `schema`'s head, in one
/// transaction.
///
/// Version 0 is an empty file: it takes the baseline, the seed and every
/// arm. A version above the head was written by a later build and is refused
/// rather than half-understood. `PRAGMA user_version` is transactional, so a
/// failure partway leaves the database at the version it came in at.
///
/// The chain runs with foreign keys off, since an arm that rebuilds a table
/// drops one that others reference, and `PRAGMA foreign_key_check` stands in
/// for them at the end. That costs `ON DELETE CASCADE`: an arm that deletes a
/// parent deletes its children itself. The pragma is a no-op inside a
/// transaction, so this refuses to run inside one, and puts enforcement back
/// however the chain ends.
pub fn migrate(conn: &Connection, schema: &Schema) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let head = schema.head();
    if current == head {
        return Ok(());
    }
    if current > head {
        anyhow::bail!(
            "database is at schema version {current}, newer than this build ({head}); \
             open it with the build that wrote it{}",
            or_remedy(schema)
        );
    }
    let enforcing: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    conn.pragma_update(None, "foreign_keys", false)?;
    // SQLite ignores the pragma inside a transaction without an error, so
    // the switch is read back.
    let off: bool = !conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
    anyhow::ensure!(
        off,
        "the schema chain cannot run inside a transaction; open the database \
         through sqlite::open or sqlite::open_in_memory, which migrate before \
         anything else touches the connection"
    );
    let migrated = run_chain(conn, schema, current, head);
    let restored = conn.pragma_update(None, "foreign_keys", enforcing);
    // The chain's own failure first: it says what went wrong.
    migrated?;
    restored?;
    Ok(())
}

fn run_chain(conn: &Connection, schema: &Schema, current: i64, head: i64) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    if current == 0 {
        tx.execute_batch(schema.baseline)?;
        tx.execute_batch(schema.seed)?;
    }
    for arm in schema.chain.iter().filter(|arm| arm.version > current) {
        tx.execute_batch(arm.sql)?;
        if let Some(data) = arm.data {
            data(&tx)?;
        }
    }
    check_references(&tx, schema, head)?;
    tx.pragma_update(None, "user_version", head)?;
    tx.commit()?;
    Ok(())
}

/// Refuse a chain that has left a row pointing at one that is not there.
/// Whole-database scope, so an orphan written before this check existed
/// stops the next upgrade too: the message names the way out.
fn check_references(conn: &Connection, schema: &Schema, head: i64) -> Result<()> {
    let orphan: Option<(String, String)> = conn
        .query_row(
            "SELECT \"table\", \"parent\" FROM pragma_foreign_key_check",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((table, parent)) = orphan {
        anyhow::bail!(
            "migrating to schema version {head} would leave a row in {table} naming a \
             {parent} that is not there; the database is unchanged. Restore the most \
             recent backup{}",
            or_remedy(schema)
        );
    }
    Ok(())
}

fn or_remedy(schema: &Schema) -> String {
    schema
        .remedy
        .map(|r| format!(", or {r}"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::row_id!(WidgetId, "widget");

    #[test]
    fn a_row_id_round_trips_through_sqlite_as_its_integer() {
        let conn = Connection::open_in_memory().unwrap();
        let back: WidgetId = conn
            .query_row("SELECT ?1", [WidgetId(42)], |r| r.get(0))
            .unwrap();
        assert_eq!(back, WidgetId(42));
        let raw: i64 = conn
            .query_row("SELECT ?1", [WidgetId(42)], |r| r.get(0))
            .unwrap();
        assert_eq!(raw, 42);
    }

    #[test]
    fn a_null_where_a_row_id_belongs_is_an_error_rather_than_a_zero() {
        let conn = Connection::open_in_memory().unwrap();
        let read: rusqlite::Result<WidgetId> = conn.query_row("SELECT NULL", [], |r| r.get(0));
        assert!(read.is_err());
    }

    #[test]
    fn a_row_id_displays_as_the_bare_number() {
        assert_eq!(WidgetId(7).to_string(), "7");
    }

    const BASELINE: &str = "CREATE TABLE t (a INTEGER)";

    const ONE_ARM: &[Migration] = &[Migration {
        version: 2,
        sql: "ALTER TABLE t ADD COLUMN b INTEGER",
        data: None,
    }];

    fn schema(chain: &[Migration]) -> Schema<'_> {
        Schema {
            baseline: BASELINE,
            seed: "",
            chain,
            remedy: None,
        }
    }

    fn version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    fn columns(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('t')")
            .unwrap();
        let found = stmt.query_map([], |r| r.get(0)).unwrap();
        found.collect::<rusqlite::Result<Vec<String>>>().unwrap()
    }

    fn foreign_keys(conn: &Connection) -> bool {
        conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap()
    }

    /// A database at version 1 with the baseline and one row in it.
    fn at_version_one() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(BASELINE).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn
    }

    /// A fresh directory named for the test, so tests running at once in one
    /// process never share one.
    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "finance_utils_sqlite_{label}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_empty_database_takes_the_baseline_and_then_the_whole_chain() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn, &schema(ONE_ARM)).unwrap();
        assert_eq!(version(&conn), 2);
        assert_eq!(columns(&conn), ["a", "b"]);
    }

    #[test]
    fn an_empty_database_takes_the_seed_before_any_arm() {
        let conn = Connection::open_in_memory().unwrap();
        let seeded = Schema {
            seed: "INSERT INTO t (a) VALUES (7)",
            ..schema(ONE_ARM)
        };
        migrate(&conn, &seeded).unwrap();
        let a: i64 = conn.query_row("SELECT a FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(a, 7);
    }

    #[test]
    fn a_database_at_the_head_version_is_left_alone() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn, &schema(ONE_ARM)).unwrap();
        migrate(&conn, &schema(ONE_ARM)).unwrap();
        assert_eq!(version(&conn), 2);
        assert_eq!(columns(&conn), ["a", "b"]);
    }

    #[test]
    fn a_database_at_version_one_takes_the_chain_and_neither_the_baseline_nor_the_seed() {
        let conn = at_version_one();
        let seeded = Schema {
            seed: "INSERT INTO t (a) VALUES (7)",
            ..schema(ONE_ARM)
        };
        migrate(&conn, &seeded).unwrap();
        assert_eq!(version(&conn), 2);
        assert_eq!(columns(&conn), ["a", "b"]);
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn a_database_from_a_newer_build_is_refused_and_left_unwritten() {
        let conn = at_version_one();
        conn.pragma_update(None, "user_version", 3).unwrap();
        let err = migrate(&conn, &schema(ONE_ARM)).unwrap_err().to_string();
        assert!(err.contains("version 3"), "{err}");
        assert!(err.contains("newer than this build"), "{err}");
        assert!(err.ends_with("the build that wrote it"), "{err}");
        assert_eq!(version(&conn), 3);
    }

    #[test]
    fn a_refusal_names_the_remedy_the_schema_gives() {
        let conn = at_version_one();
        conn.pragma_update(None, "user_version", 3).unwrap();
        let with_remedy = Schema {
            remedy: Some("delete the file and re-import"),
            ..schema(ONE_ARM)
        };
        let err = migrate(&conn, &with_remedy).unwrap_err().to_string();
        assert!(
            err.ends_with("the build that wrote it, or delete the file and re-import"),
            "{err}"
        );
    }

    #[test]
    fn the_chain_refuses_to_run_with_a_transaction_already_open() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn.execute_batch("BEGIN").unwrap();
        let err = migrate(&conn, &schema(ONE_ARM)).unwrap_err().to_string();
        assert!(err.contains("cannot run inside a transaction"), "{err}");
    }

    fn double_a_into_b(conn: &Connection) -> Result<()> {
        conn.execute("UPDATE t SET b = a * 2", [])?;
        Ok(())
    }

    #[test]
    fn an_arms_data_half_runs_after_its_sql() {
        const WITH_DATA: &[Migration] = &[Migration {
            version: 2,
            sql: "ALTER TABLE t ADD COLUMN b INTEGER",
            data: Some(double_a_into_b),
        }];
        let conn = at_version_one();
        conn.execute("INSERT INTO t (a) VALUES (21)", []).unwrap();
        migrate(&conn, &schema(WITH_DATA)).unwrap();
        let b: i64 = conn.query_row("SELECT b FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(b, 42);
    }

    #[test]
    fn an_arm_that_fails_leaves_the_version_and_the_schema_untouched() {
        const SECOND_ARM_IS_BROKEN: &[Migration] = &[
            Migration {
                version: 2,
                sql: "ALTER TABLE t ADD COLUMN b INTEGER",
                data: None,
            },
            Migration {
                version: 3,
                sql: "ALTER TABLE nonexistent ADD COLUMN c INTEGER",
                data: None,
            },
        ];
        let conn = at_version_one();
        migrate(&conn, &schema(SECOND_ARM_IS_BROKEN)).unwrap_err();
        assert_eq!(version(&conn), 1);
        assert_eq!(columns(&conn), ["a"]);
    }

    #[test]
    fn foreign_key_enforcement_is_put_back_however_the_chain_ends() {
        const BROKEN: &[Migration] = &[Migration {
            version: 2,
            sql: "ALTER TABLE nonexistent ADD COLUMN c INTEGER",
            data: None,
        }];
        let conn = at_version_one();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&conn, &schema(ONE_ARM)).unwrap();
        assert!(foreign_keys(&conn));

        let conn = at_version_one();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&conn, &schema(BROKEN)).unwrap_err();
        assert!(foreign_keys(&conn));
    }

    #[test]
    fn an_arm_may_rebuild_a_table_that_others_reference() {
        const BASE: &str = "CREATE TABLE p (id INTEGER PRIMARY KEY); \
                            CREATE TABLE c (p_id INTEGER REFERENCES p(id)); \
                            INSERT INTO p (id) VALUES (1); INSERT INTO c (p_id) VALUES (1);";
        const REBUILD: &[Migration] = &[Migration {
            version: 2,
            sql: "CREATE TABLE p_new (id INTEGER PRIMARY KEY, name TEXT); \
                  INSERT INTO p_new (id) SELECT id FROM p; \
                  DROP TABLE p; ALTER TABLE p_new RENAME TO p;",
            data: None,
        }];
        let conn = open_in_memory(&Schema {
            baseline: BASE,
            ..schema(&[])
        })
        .unwrap();
        migrate(
            &conn,
            &Schema {
                baseline: BASE,
                ..schema(REBUILD)
            },
        )
        .unwrap();
        assert_eq!(version(&conn), 2);
    }

    #[test]
    fn a_chain_that_leaves_an_orphan_is_refused_and_taken_back() {
        const BASE: &str = "CREATE TABLE p (id INTEGER PRIMARY KEY); \
                            CREATE TABLE c (p_id INTEGER REFERENCES p(id)); \
                            INSERT INTO p (id) VALUES (1); INSERT INTO c (p_id) VALUES (1);";
        const ORPHANS: &[Migration] = &[Migration {
            version: 2,
            sql: "DELETE FROM p",
            data: None,
        }];
        let conn = open_in_memory(&Schema {
            baseline: BASE,
            ..schema(&[])
        })
        .unwrap();
        let err = migrate(
            &conn,
            &Schema {
                baseline: BASE,
                remedy: Some("re-import"),
                ..schema(ORPHANS)
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("a row in c naming a p"), "{err}");
        assert!(err.ends_with("most recent backup, or re-import"), "{err}");
        assert_eq!(version(&conn), 1);
        let parents: i64 = conn
            .query_row("SELECT COUNT(*) FROM p", [], |r| r.get(0))
            .unwrap();
        assert_eq!(parents, 1);
    }

    #[test]
    fn an_arm_declaring_a_version_its_position_does_not_give_it_is_reported() {
        const SKIPS: &[Migration] = &[Migration {
            version: 3,
            sql: "",
            data: None,
        }];
        assert!(schema(ONE_ARM).check_versions().is_ok());
        let err = schema(SKIPS).check_versions().unwrap_err().to_string();
        assert!(err.contains("declares version 3, not 2"), "{err}");
    }

    #[test]
    fn opening_a_file_creates_its_parent_directory_and_enforces_foreign_keys() {
        let dir = scratch("parent");
        let path = dir.join("nested").join("app.db");
        let conn = open(&path, &schema(ONE_ARM)).unwrap();
        assert!(path.exists());
        assert!(foreign_keys(&conn));
        assert_eq!(version(&conn), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_error_opening_a_file_names_its_path() {
        let dir = scratch("newer");
        let path = dir.join("app.db");
        drop(open(&path, &schema(ONE_ARM)).unwrap());
        let err = open(&path, &schema(&[])).unwrap_err();
        assert!(
            format!("{err:#}").contains(&path.display().to_string()),
            "{err:#}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_snapshot_holds_writes_still_in_the_wal_of_an_open_database() {
        let dir = scratch("snapshot");
        let path = dir.join("app.db");
        let conn = open(&path, &schema(ONE_ARM)).unwrap();
        conn.execute("INSERT INTO t (a, b) VALUES (1, 2)", [])
            .unwrap();
        let copy = dir.join("copy.db");
        snapshot(&path, &copy).unwrap();
        let rows: i64 = Connection::open(&copy)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshotting_a_path_with_no_database_is_an_error_rather_than_an_empty_copy() {
        let dir = scratch("missing");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(snapshot(&dir.join("missing.db"), &dir.join("copy.db")).is_err());
        assert!(!dir.join("missing.db").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_new_database_and_its_wal_are_readable_only_by_their_owner() {
        let dir = scratch("owner_only");
        let path = dir.join("app.db");
        let _conn = open(&path, &schema(ONE_ARM)).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir.join("app.db-wal")), 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_database_keeps_the_permissions_it_was_given() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("kept_mode");
        let path = dir.join("app.db");
        drop(open(&path, &schema(ONE_ARM)).unwrap());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        drop(open(&path, &schema(ONE_ARM)).unwrap());
        assert_eq!(mode(&path), 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn exclusive(path: &Path) -> Result<Exclusive> {
        Exclusive::open(path, &schema(ONE_ARM), "Ledger")
    }

    #[test]
    fn a_second_open_of_a_held_database_is_refused_naming_the_path_and_the_application() {
        let dir = scratch("lock_held");
        let path = dir.join("app.db");
        let _first = exclusive(&path).unwrap();
        assert_eq!(
            exclusive(&path).unwrap_err().to_string(),
            format!(
                "{} is already open -- quit the other instance of Ledger first",
                path.display()
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_refused_open_does_not_migrate_the_database() {
        let dir = scratch("lock_before_open");
        let path = dir.join("app.db");
        let first = Exclusive::open(&path, &schema(&[]), "Ledger").unwrap();
        exclusive(&path).unwrap_err();
        assert_eq!(version(&first), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_database_can_be_opened_again_once_the_first_is_dropped() {
        let dir = scratch("lock_released");
        let path = dir.join("app.db");
        drop(exclusive(&path).unwrap());
        exclusive(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_open_that_fails_after_locking_releases_the_lock() {
        let dir = scratch("lock_failed_open");
        let path = dir.join("app.db");
        drop(exclusive(&path).unwrap());
        Exclusive::open(&path, &schema(&[]), "Ledger").unwrap_err();
        exclusive(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_lock_is_per_database_so_a_second_path_opens_alongside() {
        let dir = scratch("lock_per_path");
        let _first = exclusive(&dir.join("one.db")).unwrap();
        let _second = exclusive(&dir.join("two.db")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A symlink is a second spelling of the same file, and a lock keyed on
    /// the spelling would let both run at once.
    #[cfg(unix)]
    #[test]
    fn a_database_reached_through_a_symlink_shares_its_lock() {
        let dir = scratch("lock_symlink");
        let real = dir.join("real");
        let path = real.join("app.db");
        let _first = exclusive(&path).unwrap();
        let file_link = dir.join("link.db");
        std::os::unix::fs::symlink(&path, &file_link).unwrap();
        let dir_link = dir.join("linked");
        std::os::unix::fs::symlink(&real, &dir_link).unwrap();
        for link in [file_link, dir_link.join("app.db")] {
            let err = exclusive(&link).unwrap_err().to_string();
            assert!(err.contains("is already open"), "{err}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_lock_file_is_hidden_beside_the_database_it_guards() {
        let dir = scratch("lock_name");
        let _held = exclusive(&dir.join("app.db")).unwrap();
        assert!(dir.join(".app.db.lock").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_held_database_can_still_be_snapshotted() {
        let dir = scratch("lock_snapshot");
        let path = dir.join("app.db");
        let _held = exclusive(&path).unwrap();
        let copy = dir.join("copy.db");
        snapshot(&path, &copy).unwrap();
        assert!(copy.is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn databases_in_memory_take_no_lock() {
        let first = Exclusive::open_in_memory(&schema(ONE_ARM)).unwrap();
        let second = Exclusive::open_in_memory(&schema(ONE_ARM)).unwrap();
        assert!(first._lock.is_none() && second._lock.is_none());
        assert_eq!(version(&first), 2);
    }

    fn counter() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE tally (n INTEGER NOT NULL)")
            .unwrap();
        conn
    }

    fn tallies(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM tally", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn a_transaction_commits_and_returns_the_closures_value() {
        let conn = counter();
        let value = transaction(&conn, |tx| {
            tx.execute("INSERT INTO tally VALUES (1)", [])?;
            Ok(7)
        })
        .unwrap();
        assert_eq!(value, 7);
        assert!(conn.is_autocommit(), "the transaction was left open");
        assert_eq!(tallies(&conn), 1);
    }

    #[test]
    fn a_transaction_whose_closure_fails_leaves_nothing_behind() {
        let conn = counter();
        let result: Result<()> = transaction(&conn, |tx| {
            tx.execute("INSERT INTO tally VALUES (1)", [])?;
            anyhow::bail!("halfway")
        });
        assert_eq!(result.unwrap_err().to_string(), "halfway");
        assert!(conn.is_autocommit(), "the transaction was left open");
        assert_eq!(tallies(&conn), 0);
    }

    /// An application whose own handle wraps the connection passes itself to
    /// the closure rather than the connection it is given.
    #[test]
    fn a_write_through_the_original_connection_is_inside_the_transaction() {
        let conn = counter();
        let result: Result<()> = transaction(&conn, |_| {
            conn.execute("INSERT INTO tally VALUES (1)", [])?;
            anyhow::bail!("halfway")
        });
        assert!(result.is_err());
        assert_eq!(tallies(&conn), 0);
    }

    #[test]
    fn a_transaction_inside_another_is_refused() {
        let conn = counter();
        let result = transaction(&conn, |tx| transaction(tx, |_| Ok(())));
        assert!(result.is_err());
        assert!(conn.is_autocommit(), "the transaction was left open");
    }

    #[test]
    fn only_a_changed_row_counts_as_rows_written() {
        let conn = counter();
        assert!(!wrote_rows(&conn), "creating a table wrote no row");
        conn.execute("DELETE FROM tally", []).unwrap();
        assert!(!wrote_rows(&conn), "a delete that matched nothing");
        conn.execute("INSERT INTO tally VALUES (1)", []).unwrap();
        assert!(wrote_rows(&conn));
    }

    #[test]
    fn reopening_a_database_starts_with_no_rows_written() {
        let dir = scratch("wrote_rows");
        let path = dir.join("app.db");
        let schema = Schema {
            seed: "INSERT INTO t (a) VALUES (1);",
            ..schema(&[])
        };
        assert!(
            wrote_rows(&open(&path, &schema).unwrap()),
            "the seed is rows"
        );
        assert!(!wrote_rows(&open(&path, &schema).unwrap()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
