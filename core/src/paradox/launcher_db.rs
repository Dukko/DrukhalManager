//! Mirroring the load order into the Paradox Launcher's database
//! (`launcher-v2.sqlite`), so the launcher shows the same mod list.
//!
//! The launcher reads its playsets from this database, not `dlc_load.json`.
//! Like Irony Mod Manager's `SQLiteExporter`
//! (MIT, © 2020 Mario, https://github.com/bcssov/IronyModManager), this keeps
//! one playset of our own, lists its mods by the launcher's internal mod ids,
//! and registers installed local and Steam Workshop mods the launcher hasn't
//! seen yet.
//! Never-overwritten `.orig.sqlite` backup preservation is adapted from
//! Codex: Stellaris (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};

use super::steam::ItemState;

pub const FILE_NAME: &str = "launcher-v2.sqlite";
const BACKUPS_KEPT: usize = 10;

/// One enabled mod, in load order.
#[derive(Debug, Clone)]
pub struct PlaysetMod {
    /// e.g. `mod/ugc_123.mod`; the launcher calls this `gameRegistryId`.
    pub registry_id: String,
    pub steam_id: Option<u64>,
    pub name: String,
    /// The mod's folder, or zip file when `is_archive` is set; needed to
    /// register a local or Steam Workshop mod.
    pub dir: Option<PathBuf>,
    /// Whether `dir` points to a `.zip` archive from `archive=`.
    pub is_archive: bool,
    pub tags: Vec<String>,
    pub supported_version: String,
    /// What Steam says about a Workshop mod; `None` for local mods or when
    /// Steam's manifest couldn't be read.
    pub steam: Option<ItemState>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    /// Mods the launcher doesn't know and that couldn't be registered
    /// (e.g. unsubscribed/downloading Steam items or missing files). They're
    /// left out of the playset.
    pub missing: Vec<String>,
    /// Local or Steam Workshop mods newly registered with the launcher.
    pub registered: Vec<String>,
}

/// Writes `mods` as the playset `playset` and makes it the active one.
/// Returns `Ok(None)` if the launcher has never been run (no database).
pub fn sync(user_dir: &Path, backup_dir: &Path, playset: &str, mods: &[PlaysetMod]) -> Result<Option<Synced>, String> {
    let path = user_dir.join(FILE_NAME);
    if !path.is_file() {
        return Ok(None);
    }
    let mut db = Connection::open(&path).map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_secs(3)).map_err(|e| e.to_string())?;
    backup(&db, backup_dir).map_err(|e| format!("could not back up the launcher database: {e}"))?;
    write(&mut db, user_dir, playset, mods).map(Some).map_err(busy_message)
}

fn busy_message(e: rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::DatabaseBusy => {
            "the Paradox Launcher is using its database; close it and save again".to_owned()
        }
        e => e.to_string(),
    }
}

/// The launcher's playsets with their enabled mods' descriptor ids, in
/// order, for importing. Empty if the launcher has never been run.
pub fn playsets(user_dir: &Path) -> Result<Vec<(String, Vec<String>)>, String> {
    let path = user_dir.join(FILE_NAME);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    let read = || -> rusqlite::Result<Vec<(String, Vec<String>)>> {
        let mut playsets = Vec::new();
        let mut names = db.prepare("SELECT id, name FROM playsets WHERE isRemoved = 0 ORDER BY name")?;
        let mut mods = db.prepare("SELECT m.gameRegistryId FROM playsets_mods pm JOIN mods m ON m.id = pm.modId WHERE pm.playsetId = ?1 AND pm.enabled = 1 AND m.gameRegistryId IS NOT NULL ORDER BY pm.position")?;
        for row in names.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, name) = row?;
            let ids = mods.query_map([&id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            playsets.push((name, ids));
        }
        Ok(playsets)
    };
    read().map_err(busy_message)
}

/// Renames a playset, if it exists.
pub fn rename(user_dir: &Path, from: &str, to: &str) -> Result<(), String> {
    let path = user_dir.join(FILE_NAME);
    if !path.is_file() {
        return Ok(());
    }
    let db = Connection::open(&path).map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_secs(3)).map_err(|e| e.to_string())?;
    db.execute(
        "UPDATE playsets SET name = ?2, updatedOn = ?3 WHERE name = ?1 AND isRemoved = 0",
        params![from, to, now_ms()],
    )
    .map(|_| ())
    .map_err(busy_message)
}

/// Updates a local mod's registry id, display name, and folder in the
/// launcher's database, if it is registered there.
pub fn rename_mod(user_dir: &Path, old_registry_id: &str, new_registry_id: &str, new_name: &str, new_dir: &Path) -> Result<(), String> {
    let path = user_dir.join(FILE_NAME);
    if !path.is_file() {
        return Ok(());
    }
    let db = Connection::open(&path).map_err(|e| e.to_string())?;
    db.busy_timeout(std::time::Duration::from_secs(3)).map_err(|e| e.to_string())?;
    let dir_path = crate::platform::launcher_dir_path(user_dir, new_dir);
    let has_cause = has_column(&db, "mods", "cause").map_err(busy_message)?;
    let sql = if has_cause {
        "UPDATE mods SET gameRegistryId = ?2, displayName = ?3, dirPath = ?4, status = 'ready_to_play', cause = NULL WHERE gameRegistryId = ?1 AND source = 'local'"
    } else {
        "UPDATE mods SET gameRegistryId = ?2, displayName = ?3, dirPath = ?4, status = 'ready_to_play' WHERE gameRegistryId = ?1 AND source = 'local'"
    };
    db.execute(sql, params![old_registry_id, new_registry_id, new_name, dir_path])
        .map(|_| ())
        .map_err(busy_message)
}

fn has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for name in rows {
        if name?.eq_ignore_ascii_case(col) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

fn descriptor_file_name(registry_id: &str) -> &str {
    registry_id.rsplit(['/', '\\']).next().unwrap_or(registry_id)
}

fn has_numeric_prefix_mod(registry_id: &str, prefix: &str) -> bool {
    let lower = descriptor_file_name(registry_id).to_ascii_lowercase();
    lower
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".mod"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_steam_descriptor(registry_id: &str) -> bool {
    has_numeric_prefix_mod(registry_id, "ugc_")
}

fn is_pdx_descriptor(registry_id: &str) -> bool {
    has_numeric_prefix_mod(registry_id, "pdx_")
}

/// Paradox Launcher's `dirPath` and `archivePath` for a mod folder or `.zip`.
/// For archive mods, `dirPath` must still hold the parent folder because the
/// launcher calls `path.dirname(dirPath)` during Steam mod installation.
fn launcher_paths(user_dir: &Path, path: &Path, is_archive: bool) -> (String, Option<String>) {
    if is_archive {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path);
        (
            crate::platform::launcher_dir_path(user_dir, dir),
            Some(crate::platform::launcher_dir_path(user_dir, path)),
        )
    } else {
        (crate::platform::launcher_dir_path(user_dir, path), None)
    }
}

/// A consistent copy, including anything still in the write-ahead log.
fn backup(db: &Connection, dir: &Path) -> rusqlite::Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let orig = dir.join("launcher-v2.orig.sqlite");
    if !orig.exists() {
        db.execute("VACUUM INTO ?1", [orig.to_string_lossy()])?;
    }
    let target = dir.join(format!("launcher-v2-{}.sqlite", now_ms()));
    db.execute("VACUUM INTO ?1", [target.to_string_lossy()])?;

    let mut backups: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("launcher-v2-")))
                .collect()
        })
        .unwrap_or_default();
    backups.sort();
    for old in backups.iter().rev().skip(BACKUPS_KEPT) {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

fn write(db: &mut Connection, user_dir: &Path, playset_name: &str, mods: &[PlaysetMod]) -> rusqlite::Result<Synced> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let has_cause = has_column(&tx, "mods", "cause")?;
    let has_archive_path = has_column(&tx, "mods", "archivePath")?;
    let mut synced = Synced::default();

    let mut ids = Vec::new();
    for m in mods {
        let is_ugc = is_steam_descriptor(&m.registry_id);
        let is_pdx = is_pdx_descriptor(&m.registry_id);
        let is_steam = is_ugc && m.steam_id.is_some();
        let is_local = !is_ugc && !is_pdx;
        let steam_ready = !matches!(m.steam, Some(ItemState::Unsubscribed | ItemState::Downloading));

        let mut id: Option<String> = tx
            .query_row(
                "SELECT id FROM mods WHERE gameRegistryId = ?1 ORDER BY CASE WHEN status = 'ready_to_play' THEN 0 ELSE 1 END LIMIT 1",
                [&m.registry_id],
                |r| r.get(0),
            )
            .optional()?;
        if id.is_none()
            && is_steam
            && let Some(steam_id) = m.steam_id
        {
            id = tx
                .query_row(
                    "SELECT id FROM mods WHERE steamId = ?1 AND source = 'steam' ORDER BY CASE WHEN status = 'ready_to_play' THEN 0 ELSE 1 END LIMIT 1",
                    [steam_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
        }
        if let Some(existing) = &id
            && let Some(dir) = &m.dir
        {
            let (dir_path, archive_path) = launcher_paths(user_dir, dir, m.is_archive);
            if is_local {
                update_local_mod(&tx, existing, &m.name, &dir_path, archive_path.as_deref(), has_cause, has_archive_path)?;
            } else if is_steam && steam_ready {
                update_steam_mod(&tx, existing, m, &dir_path, archive_path.as_deref(), has_cause, has_archive_path)?;
            }
        }
        if id.is_none()
            && let Some(dir) = &m.dir
        {
            let (dir_path, archive_path) = launcher_paths(user_dir, dir, m.is_archive);
            if is_local {
                let new_id = uuid::Uuid::new_v4().to_string();
                insert_mod(&tx, &new_id, None, m, &dir_path, archive_path.as_deref(), "local", now_ms(), has_archive_path)?;
                synced.registered.push(m.name.clone());
                id = Some(new_id);
            } else if is_steam
                && steam_ready
                && let Some(steam_id) = m.steam_id
            {
                let new_id = uuid::Uuid::new_v4().to_string();
                let steam_id = steam_id.to_string();
                insert_mod(
                    &tx,
                    &new_id,
                    Some(&steam_id),
                    m,
                    &dir_path,
                    archive_path.as_deref(),
                    "steam",
                    now_secs(),
                    has_archive_path,
                )?;
                synced.registered.push(m.name.clone());
                id = Some(new_id);
            }
        }
        match id {
            Some(id) => ids.push(id),
            None => synced.missing.push(m.name.clone()),
        }
    }

    let playset: Option<String> = tx
        .query_row("SELECT id FROM playsets WHERE name = ?1 AND isRemoved = 0", [playset_name], |r| r.get(0))
        .optional()?;
    let playset = match playset {
        Some(id) => {
            tx.execute("UPDATE playsets SET updatedOn = ?2 WHERE id = ?1", params![id, now_ms()])?;
            id
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO playsets (id, name, isActive, loadOrder, createdOn) VALUES (?1, ?2, 0, 'custom', ?3)",
                params![id, playset_name, now_ms()],
            )?;
            id
        }
    };
    tx.execute("UPDATE playsets SET isActive = (id = ?1)", [&playset])?;
    tx.execute("DELETE FROM playsets_mods WHERE playsetId = ?1", [&playset])?;
    for (position, id) in ids.iter().enumerate() {
        tx.execute(
            "INSERT INTO playsets_mods (playsetId, modId, enabled, position) VALUES (?1, ?2, 1, ?3)",
            params![playset, id, position as i64],
        )?;
    }
    tx.commit()?;
    Ok(synced)
}

fn update_local_mod(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    name: &str,
    dir_path: &str,
    archive_path: Option<&str>,
    has_cause: bool,
    has_archive_path: bool,
) -> rusqlite::Result<()> {
    let mut sql = String::from("UPDATE mods SET displayName = ?2, dirPath = ?3, status = 'ready_to_play'");
    let mut values: Vec<&dyn rusqlite::ToSql> = vec![&id, &name, &dir_path];
    if has_cause {
        sql.push_str(", cause = NULL");
    }
    if has_archive_path {
        sql.push_str(", archivePath = ?4");
        values.push(&archive_path);
    }
    sql.push_str(" WHERE id = ?1 AND source = 'local'");
    tx.execute(&sql, params_from_iter(values))?;
    Ok(())
}

fn update_steam_mod(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    m: &PlaysetMod,
    dir_path: &str,
    archive_path: Option<&str>,
    has_cause: bool,
    has_archive_path: bool,
) -> rusqlite::Result<()> {
    let mut sql = String::from(
        "UPDATE mods SET gameRegistryId = COALESCE(NULLIF(gameRegistryId, ''), ?2), displayName = COALESCE(NULLIF(displayName, ''), ?3), dirPath = ?4, status = 'ready_to_play'",
    );
    let reg = &m.registry_id;
    let name = &m.name;
    let mut values: Vec<&dyn rusqlite::ToSql> = vec![&id, &reg, &name, &dir_path];
    if has_cause {
        sql.push_str(", cause = NULL");
    }
    if has_archive_path {
        sql.push_str(", archivePath = ?5");
        values.push(&archive_path);
    }
    sql.push_str(" WHERE id = ?1 AND source = 'steam'");
    tx.execute(&sql, params_from_iter(values))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_mod(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    steam_id: Option<&str>,
    m: &PlaysetMod,
    dir_path: &str,
    archive_path: Option<&str>,
    source: &str,
    created_date: i64,
    has_archive_path: bool,
) -> rusqlite::Result<()> {
    let tags = serde_json::to_string(&m.tags).unwrap_or_else(|_| "[]".to_owned());
    let reg = &m.registry_id;
    let name = &m.name;
    let req_ver = &m.supported_version;
    let (archive_col, archive_val) = if has_archive_path { (", archivePath", ", ?10") } else { ("", "") };
    let sql = format!(
        "INSERT INTO mods (id, steamId, gameRegistryId, displayName, tags, requiredVersion, dirPath, status, source, isNew, createdDate, isMetadataApplied, metadataStatus, keepLatest{archive_col})
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'ready_to_play', ?8, 0, ?9, 0, 'not_applied', 1{archive_val})"
    );
    let mut values: Vec<&dyn rusqlite::ToSql> = vec![&id, &steam_id, &reg, &name, &tags, &req_ver, &dir_path, &source, &created_date];
    if has_archive_path {
        values.push(&archive_path);
    }
    tx.execute(&sql, params_from_iter(values))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of the launcher's schema this module touches.
    const SCHEMA: &str = "
        CREATE TABLE mods (id char(36) primary key, steamId varchar(255), gameRegistryId text, displayName varchar(255), tags json default '[]',
            requiredVersion varchar(255), dirPath text, status text not null, source text not null, isNew boolean, createdDate datetime,
            isMetadataApplied boolean not null default '0', metadataStatus text not null default 'not_applied', keepLatest boolean not null default '1');
        CREATE TABLE playsets (id char(36) primary key, name varchar(255) not null, isActive boolean, loadOrder varchar(255), createdOn datetime not null,
            updatedOn datetime, isRemoved boolean not null default false);
        CREATE TABLE playsets_mods (playsetId char(36) not null, modId char(36) not null, enabled boolean default '1', position integer);
        INSERT INTO mods (id, steamId, gameRegistryId, status, source) VALUES ('m1', '111', 'mod/ugc_111.mod', 'ready_to_play', 'steam');
        INSERT INTO mods (id, steamId, gameRegistryId, status, source) VALUES ('m2', '222', 'mod/old_name.mod', 'ready_to_play', 'steam');
        INSERT INTO playsets (id, name, isActive, createdOn) VALUES ('irony', 'IronyModManager', 1, 0);";

    fn playset_mod(registry_id: &str, steam_id: Option<u64>, dir: Option<&str>) -> PlaysetMod {
        PlaysetMod {
            registry_id: registry_id.into(),
            steam_id,
            name: registry_id.into(),
            dir: dir.map(PathBuf::from),
            is_archive: false,
            tags: vec!["Fixes".into()],
            supported_version: "v4.5.*".into(),
            steam: None,
        }
    }

    #[test]
    fn writes_active_playset_in_order() {
        let dir = std::env::temp_dir().join(format!("drukhal-launcher-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Connection::open(dir.join(FILE_NAME)).unwrap().execute_batch(SCHEMA).unwrap();

        let mods = [
            playset_mod("mod/patch.mod", None, Some("/mods/patch")),
            playset_mod("mod/ugc_222.mod", Some(222), None),
            playset_mod("mod/ugc_111.mod", Some(111), None),
            playset_mod("mod/ugc_999.mod", Some(999), None),
        ];
        let synced = sync(&dir, &dir.join("backups"), "DrukhalManager", &mods).unwrap().unwrap();
        assert_eq!(
            synced,
            Synced {
                missing: vec!["mod/ugc_999.mod".into()],
                registered: vec!["mod/patch.mod".into()]
            }
        );
        // Saving again reuses the playset and the registered mod.
        let synced = sync(&dir, &dir.join("backups"), "DrukhalManager", &mods[1..3]).unwrap().unwrap();
        assert_eq!(synced, Synced::default());

        let db = Connection::open(dir.join(FILE_NAME)).unwrap();
        let active: Vec<(String, bool)> = db
            .prepare("SELECT name, isActive FROM playsets ORDER BY name")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(active, [("DrukhalManager".to_owned(), true), ("IronyModManager".to_owned(), false)]);
        let order: Vec<String> = db
            .prepare("SELECT pm.modId FROM playsets_mods pm JOIN playsets p ON p.id = pm.playsetId WHERE p.name = 'DrukhalManager' ORDER BY position")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(order, ["m2", "m1"]);
        let local: i64 = db
            .query_row(
                "SELECT count(*) FROM mods WHERE source = 'local' AND gameRegistryId = 'mod/patch.mod'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(local, 1);
        let backup_names: Vec<String> = std::fs::read_dir(dir.join("backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(backup_names.iter().any(|n| n == "launcher-v2.orig.sqlite"));
        assert_eq!(backup_names.iter().filter(|n| n.starts_with("launcher-v2-")).count(), 2);
        drop(db);

        let listed = playsets(&dir).unwrap();
        assert_eq!(
            listed,
            [
                ("DrukhalManager".to_owned(), vec!["mod/old_name.mod".to_owned(), "mod/ugc_111.mod".to_owned()]),
                ("IronyModManager".to_owned(), vec![])
            ]
        );
        rename(&dir, "DrukhalManager", "DrukhalManager – Renamed").unwrap();
        assert_eq!(playsets(&dir).unwrap()[0].0, "DrukhalManager – Renamed");

        rename_mod(
            &dir,
            "mod/patch.mod",
            "mod/patch_renamed.mod",
            "Renamed (Patch)",
            Path::new("/mods/patch_renamed"),
        )
        .unwrap();
        let db = Connection::open(dir.join(FILE_NAME)).unwrap();
        let (reg, name, path): (String, String, String) = db
            .query_row("SELECT gameRegistryId, displayName, dirPath FROM mods WHERE source = 'local'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(
            (reg.as_str(), name.as_str(), path.as_str()),
            (
                "mod/patch_renamed.mod",
                "Renamed (Patch)",
                crate::platform::launcher_dir_path(&dir, Path::new("/mods/patch_renamed")).as_str()
            )
        );
        drop(db);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn skips_when_launcher_never_ran() {
        let dir = std::env::temp_dir().join(format!("drukhal-launcher-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(sync(&dir, &dir.join("backups"), "DrukhalManager", &[]).unwrap(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn proton_sync_and_rename_write_windows_paths_and_clear_failed_status() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("drukhal-launcher-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("SteamLibrary");
        let pfx = lib.join("steamapps/compatdata/281990/pfx");
        let user = pfx.join("drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        let patch_dir = user.join("mod/drukhal_patch_existing");
        let extra_dir = lib.join("Extra/custom");
        std::fs::create_dir_all(&patch_dir).unwrap();
        std::fs::create_dir_all(&extra_dir).unwrap();
        std::fs::create_dir_all(pfx.join("dosdevices")).unwrap();
        symlink("../drive_c", pfx.join("dosdevices/c:")).unwrap();
        symlink(&lib, pfx.join("dosdevices/s:")).unwrap();

        let schema_with_cause = format!(
            "{SCHEMA}
             ALTER TABLE mods ADD COLUMN cause text null default null;
             INSERT INTO mods (id, gameRegistryId, displayName, dirPath, status, source, cause)
                 VALUES ('local-1', 'mod/drukhal_patch_existing.mod', 'Existing', '/home/user/old', 'installation_failed', 'local', 'invalid_path_in_descriptor');"
        );
        Connection::open(user.join(FILE_NAME)).unwrap().execute_batch(&schema_with_cause).unwrap();

        let mods = [
            PlaysetMod {
                registry_id: "mod/drukhal_patch_existing.mod".into(),
                steam_id: None,
                name: "Existing (Patch)".into(),
                dir: Some(patch_dir),
                is_archive: false,
                tags: vec!["Fixes".into()],
                supported_version: "v4.6.*".into(),
                steam: None,
            },
            PlaysetMod {
                registry_id: "mod/drukhal_extra_custom.mod".into(),
                steam_id: None,
                name: "Custom".into(),
                dir: Some(extra_dir),
                is_archive: false,
                tags: vec![],
                supported_version: "*".into(),
                steam: None,
            },
        ];
        sync(&user, &root.join("backups"), "DrukhalManager", &mods).unwrap().unwrap();

        let db = Connection::open(user.join(FILE_NAME)).unwrap();
        let (dir_path, status, cause): (String, String, Option<String>) = db
            .query_row(
                "SELECT dirPath, status, cause FROM mods WHERE gameRegistryId = 'mod/drukhal_patch_existing.mod'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (dir_path.as_str(), status.as_str(), cause),
            (
                r"C:\users\steamuser\Documents\Paradox Interactive\Stellaris\mod\drukhal_patch_existing",
                "ready_to_play",
                None
            )
        );
        let (extra_path, extra_status): (String, String) = db
            .query_row(
                "SELECT dirPath, status FROM mods WHERE gameRegistryId = 'mod/drukhal_extra_custom.mod'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((extra_path.as_str(), extra_status.as_str()), (r"S:\Extra\custom", "ready_to_play"));
        drop(db);

        let renamed_dir = user.join("mod/drukhal_patch_renamed");
        std::fs::create_dir_all(&renamed_dir).unwrap();
        rename_mod(
            &user,
            "mod/drukhal_patch_existing.mod",
            "mod/drukhal_patch_renamed.mod",
            "Renamed (Patch)",
            &renamed_dir,
        )
        .unwrap();

        let db = Connection::open(user.join(FILE_NAME)).unwrap();
        let (dir_path, status, cause): (String, String, Option<String>) = db
            .query_row(
                "SELECT dirPath, status, cause FROM mods WHERE gameRegistryId = 'mod/drukhal_patch_renamed.mod'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (dir_path.as_str(), status.as_str(), cause),
            (
                r"C:\users\steamuser\Documents\Paradox Interactive\Stellaris\mod\drukhal_patch_renamed",
                "ready_to_play",
                None
            )
        );
        drop(db);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn registers_installed_steam_mods_and_skips_unsubscribed_or_downloading() {
        let dir = std::env::temp_dir().join(format!("drukhal-launcher-steam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let schema = format!(
            "{SCHEMA}
             ALTER TABLE mods ADD COLUMN archivePath text;
             ALTER TABLE mods ADD COLUMN cause text null default null;"
        );
        Connection::open(dir.join(FILE_NAME)).unwrap().execute_batch(&schema).unwrap();

        let mods = [
            PlaysetMod {
                steam: Some(ItemState::Installed),
                name: "Folder Mod".into(),
                ..playset_mod("mod/ugc_333.mod", Some(333), Some("/workshop/333"))
            },
            PlaysetMod {
                steam: Some(ItemState::Installed),
                name: "Archive Mod".into(),
                is_archive: true,
                ..playset_mod("mod/ugc_444.mod", Some(444), Some("/workshop/444/mod.zip"))
            },
            PlaysetMod {
                steam: None,
                name: "Manifestless Mod".into(),
                ..playset_mod("mod/ugc_555.mod", Some(555), Some("/workshop/555"))
            },
            PlaysetMod {
                steam: Some(ItemState::Unsubscribed),
                name: "Unsubscribed Mod".into(),
                ..playset_mod("mod/ugc_666.mod", Some(666), Some("/workshop/666"))
            },
            PlaysetMod {
                steam: Some(ItemState::Downloading),
                name: "Downloading Mod".into(),
                ..playset_mod("mod/ugc_667.mod", Some(667), Some("/workshop/667"))
            },
            PlaysetMod {
                name: "My Local Copy".into(),
                ..playset_mod("mod/my_copy.mod", Some(111), Some("/mods/my_copy"))
            },
            PlaysetMod {
                name: "PDX Mod".into(),
                ..playset_mod("mod/pdx_777.mod", None, Some("/mods/pdx_777"))
            },
        ];

        let synced = sync(&dir, &dir.join("backups"), "DrukhalManager", &mods).unwrap().unwrap();
        assert_eq!(
            synced,
            Synced {
                registered: vec!["Folder Mod".into(), "Archive Mod".into(), "Manifestless Mod".into(), "My Local Copy".into(),],
                missing: vec!["Unsubscribed Mod".into(), "Downloading Mod".into(), "PDX Mod".into(),],
            }
        );

        // Re-syncing reuses the newly registered rows without duplicating them.
        let resynced = sync(&dir, &dir.join("backups"), "DrukhalManager", &mods[..3]).unwrap().unwrap();
        assert_eq!(resynced, Synced::default());

        let db = Connection::open(dir.join(FILE_NAME)).unwrap();
        let folder: (String, Option<String>, String, Option<String>, String) = db
            .query_row(
                "SELECT source, steamId, dirPath, archivePath, status FROM mods WHERE gameRegistryId = 'mod/ugc_333.mod'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            folder,
            (
                "steam".into(),
                Some("333".into()),
                crate::platform::launcher_dir_path(&dir, Path::new("/workshop/333")),
                None,
                "ready_to_play".into()
            )
        );

        let archive: (String, Option<String>, String, Option<String>) = db
            .query_row(
                "SELECT source, steamId, dirPath, archivePath FROM mods WHERE gameRegistryId = 'mod/ugc_444.mod'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            archive,
            (
                "steam".into(),
                Some("444".into()),
                crate::platform::launcher_dir_path(&dir, Path::new("/workshop/444")),
                Some(crate::platform::launcher_dir_path(&dir, Path::new("/workshop/444/mod.zip")))
            )
        );

        let manifestless_count: i64 = db
            .query_row("SELECT count(*) FROM mods WHERE steamId = '555' AND source = 'steam'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(manifestless_count, 1);

        let skipped_count: i64 = db
            .query_row(
                "SELECT count(*) FROM mods WHERE gameRegistryId IN ('mod/ugc_666.mod', 'mod/ugc_667.mod', 'mod/pdx_777.mod')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(skipped_count, 0);

        let local_copy: (String, Option<String>) = db
            .query_row("SELECT source, steamId FROM mods WHERE gameRegistryId = 'mod/my_copy.mod'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(local_copy, ("local".into(), None));

        let folder_dups: i64 = db.query_row("SELECT count(*) FROM mods WHERE steamId = '333'", [], |r| r.get(0)).unwrap();
        assert_eq!(folder_dups, 1);
        drop(db);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refreshes_resubscribed_steam_mod_and_preserves_existing_id() {
        let dir = std::env::temp_dir().join(format!("drukhal-launcher-resub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let schema = format!(
            "{SCHEMA}
             ALTER TABLE mods ADD COLUMN archivePath text;
             ALTER TABLE mods ADD COLUMN cause text null default null;
             INSERT INTO mods (id, steamId, gameRegistryId, displayName, dirPath, status, source, cause)
                 VALUES ('steam-stale', '888', 'mod/ugc_888.mod', 'Original Steam Title', '/old/888', 'unsubscribed', 'steam', 'missing_archive');
             INSERT INTO mods (id, steamId, gameRegistryId, displayName, dirPath, status, source, cause)
                 VALUES ('steam-blank', '889', '', '', '/old/889', 'unsubscribed', 'steam', 'missing_archive');"
        );
        Connection::open(dir.join(FILE_NAME)).unwrap().execute_batch(&schema).unwrap();

        let mods = [
            PlaysetMod {
                steam: Some(ItemState::Installed),
                name: "Descriptor Fallback Title".into(),
                ..playset_mod("mod/ugc_888.mod", Some(888), Some("/new/888"))
            },
            PlaysetMod {
                steam: Some(ItemState::Installed),
                name: "Filled Title".into(),
                ..playset_mod("mod/ugc_889.mod", Some(889), Some("/new/889"))
            },
        ];
        let synced = sync(&dir, &dir.join("backups"), "DrukhalManager", &mods).unwrap().unwrap();
        assert_eq!(synced, Synced::default());

        let db = Connection::open(dir.join(FILE_NAME)).unwrap();
        let order: Vec<String> = db
            .prepare("SELECT pm.modId FROM playsets_mods pm JOIN playsets p ON p.id = pm.playsetId WHERE p.name = 'DrukhalManager' ORDER BY position")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(order, ["steam-stale", "steam-blank"]);

        let stale: (String, String, String, String, Option<String>) = db
            .query_row(
                "SELECT gameRegistryId, displayName, dirPath, status, cause FROM mods WHERE id = 'steam-stale'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            stale,
            (
                "mod/ugc_888.mod".into(),
                "Original Steam Title".into(),
                crate::platform::launcher_dir_path(&dir, Path::new("/new/888")),
                "ready_to_play".into(),
                None
            )
        );

        let blank: (String, String, String, String, Option<String>) = db
            .query_row(
                "SELECT gameRegistryId, displayName, dirPath, status, cause FROM mods WHERE id = 'steam-blank'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            blank,
            (
                "mod/ugc_889.mod".into(),
                "Filled Title".into(),
                crate::platform::launcher_dir_path(&dir, Path::new("/new/889")),
                "ready_to_play".into(),
                None
            )
        );
        drop(db);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn proton_sync_registers_steam_folder_and_archive_with_windows_paths() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("drukhal-launcher-proton-steam-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("SteamLibrary");
        let pfx = lib.join("steamapps/compatdata/281990/pfx");
        let user = pfx.join("drive_c/users/steamuser/Documents/Paradox Interactive/Stellaris");
        let steam_folder = lib.join("steamapps/workshop/content/281990/101");
        let steam_archive_dir = lib.join("steamapps/workshop/content/281990/102");
        let steam_archive = steam_archive_dir.join("mod.zip");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&steam_folder).unwrap();
        std::fs::create_dir_all(&steam_archive_dir).unwrap();
        std::fs::write(&steam_archive, b"PK").unwrap();
        std::fs::create_dir_all(pfx.join("dosdevices")).unwrap();
        symlink("../drive_c", pfx.join("dosdevices/c:")).unwrap();
        symlink(&lib, pfx.join("dosdevices/s:")).unwrap();

        let schema = format!("{SCHEMA} ALTER TABLE mods ADD COLUMN archivePath text;");
        Connection::open(user.join(FILE_NAME)).unwrap().execute_batch(&schema).unwrap();

        let mods = [
            PlaysetMod {
                registry_id: "mod/ugc_101.mod".into(),
                steam_id: Some(101),
                name: "Proton Folder".into(),
                dir: Some(steam_folder),
                is_archive: false,
                tags: vec!["Gameplay".into()],
                supported_version: "v4.6.*".into(),
                steam: Some(ItemState::Installed),
            },
            PlaysetMod {
                registry_id: "mod/ugc_102.mod".into(),
                steam_id: Some(102),
                name: "Proton Archive".into(),
                dir: Some(steam_archive),
                is_archive: true,
                tags: vec![],
                supported_version: "*".into(),
                steam: Some(ItemState::Installed),
            },
        ];
        let synced = sync(&user, &root.join("backups"), "DrukhalManager", &mods).unwrap().unwrap();
        assert_eq!(synced.registered, ["Proton Folder", "Proton Archive"]);
        assert!(synced.missing.is_empty());

        let db = Connection::open(user.join(FILE_NAME)).unwrap();
        let folder: (String, Option<String>) = db
            .query_row("SELECT dirPath, archivePath FROM mods WHERE gameRegistryId = 'mod/ugc_101.mod'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(folder, (r"S:\steamapps\workshop\content\281990\101".into(), None));

        let archive: (String, Option<String>) = db
            .query_row("SELECT dirPath, archivePath FROM mods WHERE gameRegistryId = 'mod/ugc_102.mod'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(
            archive,
            (
                r"S:\steamapps\workshop\content\281990\102".into(),
                Some(r"S:\steamapps\workshop\content\281990\102\mod.zip".into())
            )
        );
        drop(db);

        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn orig_sqlite_backup_survives_rotation() {
        let dir = std::env::temp_dir().join(format!("drukhal-launcher-orig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let backups = dir.join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join(FILE_NAME)).unwrap();
        db.execute_batch(&format!(
            "{SCHEMA}
             INSERT INTO playsets (id, name, isActive, loadOrder, createdOn)
                 VALUES ('p0', 'Original', 1, 'custom', 1);"
        ))
        .unwrap();
        drop(db);

        for i in 0..BACKUPS_KEPT + 3 {
            sync(&dir, &backups, &format!("Set {i}"), &[]).unwrap().unwrap();
        }
        let orig = Connection::open(backups.join("launcher-v2.orig.sqlite")).unwrap();
        let name: String = orig.query_row("SELECT name FROM playsets WHERE id = 'p0'", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "Original");
        drop(orig);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
