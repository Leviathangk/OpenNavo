// SPDX-License-Identifier: GPL-3.0-only
//! Read-only parsers for iMessage/SMS (`sms.db`, including iOS 16+ `attributedBody` & WAL journals),
//! WhatsApp (`ChatStorage.sqlite`), Call History (`CallHistory.storedata`), Voicemail, and Notes
//! from a local iOS backup, plus lossless CSV / HTML / Unicode-wrapped PDF export.

use crate::{
    AppError,
    iphone::{
        backup::{OpenedBackup, ensure_dir_chain_no_symlink, open_sqlite_readonly},
        types::*,
    },
};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Apple CoreData / Cocoa epoch (`2001-01-01T00:00:00Z`) offset from Unix epoch.
const APPLE_EPOCH_OFFSET: i64 = 978_307_200;

/// Normalize iOS `sms.db` date values (modern iOS stores nanoseconds since 2001; older iOS stores seconds).
pub fn apple_timestamp_to_unix(raw: i64) -> i64 {
    if raw == 0 {
        return 0;
    }
    let secs = if raw.abs() > 1_000_000_000_000 {
        raw / 1_000_000_000
    } else {
        raw
    };
    secs.saturating_add(APPLE_EPOCH_OFFSET)
}

/// Bounds-checked structural parser for Apple Foundation `streamtyped` (`NSArchiver`) binary
/// archives used in iOS `sms.db` `message.attributedBody`.
struct TypedStreamCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> TypedStreamCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn read_exact(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        if end > self.data.len() {
            return None;
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    /// Decode a typedstream variable-length unsigned integer.
    fn read_ts_uint(&mut self) -> Option<usize> {
        let tag = self.read_u8()?;
        if tag < 0x80 {
            Some(usize::from(tag))
        } else if tag == 0x81 {
            let b = self.read_exact(2)?;
            Some(u16::from_le_bytes([b[0], b[1]]) as usize)
        } else if tag == 0x82 {
            let b = self.read_exact(4)?;
            Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        } else if tag == 0x83 {
            let b = self.read_exact(8)?;
            usize::try_from(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))
            .ok()
        } else {
            None
        }
    }

    /// Read a length-prefixed UTF-8/ASCII token (e.g. `"streamtyped"`, type codes, or class names).
    fn read_ts_token(&mut self) -> Option<&'a str> {
        let len = self.read_ts_uint()?;
        let bytes = self.read_exact(len)?;
        std::str::from_utf8(bytes).ok()
    }

    /// Parse a typedstream object's class descriptor chain, returning the ordered list of class names
    /// (subclass first). Expects the object's leading `0x84` (`NEXT_LABEL`) to have already been consumed.
    fn read_class_chain(&mut self) -> Option<Vec<&'a str>> {
        let mut names = Vec::new();
        // A class chain is a sequence of `0x84` (new class) nodes ending in `0x85` (nil superclass)
        // or a back-reference byte (`>= 0x92`, e.g. referencing `NSObject`).
        for _ in 0..16 {
            let marker = self.read_u8()?;
            if marker == 0x85 || marker >= 0x92 {
                break;
            }
            if marker != 0x84 {
                return None;
            }
            // Class name string: either `0x84 <len><name>` (new string) or back-ref `>= 0x92`.
            let name_tag = self.read_u8()?;
            if name_tag == 0x84 {
                let cls_name = self.read_ts_token()?;
                names.push(cls_name);
            } else if name_tag < 0x92 {
                return None;
            }
            // Class version integer (e.g. 0 for NSAttributedString, 1 for NSString).
            let _version = self.read_ts_uint()?;
        }
        if names.is_empty() { None } else { Some(names) }
    }
}

/// Extract UTF-8 text from an iOS `sms.db` `message.attributedBody` (`NSAttributedString`
/// `streamtyped` binary archive) using the actual Apple `typedstream` binary grammar rather than
/// raw substring matching (so message text containing `"NSMutableString +!..."` can never spoof
/// class markers or lengths). Strictly bounds-checked; returns `None` if unparseable.
pub fn extract_attributed_body_text(blob: &[u8]) -> Option<String> {
    if blob.is_empty() {
        return None;
    }
    let mut cur = TypedStreamCursor::new(blob);
    // 1) Stream header: version byte (`0x04`), `"streamtyped"` signature, system version integer.
    let _streamer_ver = cur.read_u8()?;
    let sig = cur.read_ts_token()?;
    if sig != "streamtyped" {
        return None;
    }
    let _sys_ver = cur.read_ts_uint()?;

    // 2) Root type descriptor: `0x84` + `"@"` (object).
    if cur.read_u8()? != 0x84 {
        return None;
    }
    if cur.read_ts_token()? != "@" {
        return None;
    }

    // 3) Root object: `0x84` + class hierarchy.
    if cur.read_u8()? != 0x84 {
        return None;
    }
    let root_classes = cur.read_class_chain()?;
    let is_attributed = root_classes
        .iter()
        .any(|c| *c == "NSAttributedString" || *c == "NSMutableAttributedString");
    let is_direct_string = root_classes
        .iter()
        .any(|c| *c == "NSString" || *c == "NSMutableString");

    if is_attributed {
        // First ivar of `NSAttributedString` is its backing `NSString`/`NSMutableString` object:
        // type descriptor is either back-ref `0x92` (`"@"`) or explicit `0x84 0x01 '@'`.
        match cur.read_u8()? {
            b if b >= 0x92 => {}
            0x84 => {
                if cur.read_ts_token()? != "@" {
                    return None;
                }
            }
            _ => return None,
        }
        // Start of backing string object: `0x84` + class chain containing `NSString`/`NSMutableString`.
        if cur.read_u8()? != 0x84 {
            return None;
        }
        let str_classes = cur.read_class_chain()?;
        if !str_classes
            .iter()
            .any(|c| *c == "NSString" || *c == "NSMutableString")
        {
            return None;
        }
    } else if !is_direct_string {
        return None;
    }

    // 4) String payload header: `0x84` + type `"+"` (UTF-8 bytes) or `"*"` (C string).
    if cur.read_u8()? != 0x84 {
        return None;
    }
    let payload_type = cur.read_ts_token()?;
    if payload_type != "+" && payload_type != "*" {
        return None;
    }

    // 5) Exact typedstream byte length + UTF-8 payload, immediately followed by `0x86` (`END_OBJ`).
    let str_len = cur.read_ts_uint()?;
    let str_bytes = cur.read_exact(str_len)?;
    if cur.read_u8()? != 0x86 {
        return None;
    }
    let decoded = std::str::from_utf8(str_bytes).ok()?;
    let cleaned = decoded.trim_end_matches('\0');
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

/// Resolve an iOS SMS message's body text, falling back to `attributedBody` when `text` is NULL,
/// and clearly marking unreadable non-empty `attributedBody` blobs rather than returning empty text.
fn resolve_sms_body(text: Option<String>, attributed_body: Option<Vec<u8>>) -> String {
    if let Some(t) = text
        && !t.is_empty()
    {
        return t;
    }
    if let Some(blob) = attributed_body
        && !blob.is_empty()
    {
        return extract_attributed_body_text(&blob)
            .unwrap_or_else(|| "[Unreadable rich message content]".to_owned());
    }
    String::new()
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    for name in rows.flatten() {
        if name.eq_ignore_ascii_case(column) {
            return true;
        }
    }
    false
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, AppError> {
        let dir = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_mode_600(path: &Path) -> Result<File, AppError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    Ok(opts.open(path)?)
}

/// Streams bytes directly into an underlying writer while incrementally updating a SHA-256 hasher
/// (zero full-database `Vec<u8>` RAM buffering for multi-hundred-MB `sms.db` / `ChatStorage.sqlite`).
struct HashingWriter<'a, W: Write> {
    inner: W,
    hasher: &'a mut Sha256,
}

impl<W: Write> Write for HashingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Materialize an optional backup SQLite database together with any sibling `-wal` / `-shm` files
/// into a private `0o700` directory via bounded 64 KiB streaming I/O while hashing incrementally.
/// - Returns `Ok(None)` ONLY when the main database path is absent from `Manifest.db`.
/// - Returns `Err` if the main DB or any manifest-listed `-wal`/`-shm` fails to read, decrypt, or parse.
fn with_backup_sqlite_optional<T>(
    opened: &OpenedBackup,
    domain: &str,
    relative_path: &str,
    f: impl FnOnce(&Connection, &str) -> Result<T, AppError>,
) -> Result<Option<T>, AppError> {
    let tmp_dir = TempDirGuard::create("opennavo-ios-db-")?;
    let db_path = tmp_dir.path().join("store.sqlite");
    let mut hasher = Sha256::new();

    {
        let main_file = open_mode_600(&db_path)?;
        let mut hw = HashingWriter {
            inner: main_file,
            hasher: &mut hasher,
        };
        let Some(_) = opened.stream_optional_file_to_writer(domain, relative_path, &mut hw)? else {
            return Ok(None);
        };
        hw.flush()?;
    }

    let wal_path = tmp_dir.path().join("store.sqlite-wal");
    let has_wal = {
        let wal_file = open_mode_600(&wal_path)?;
        let mut hw = HashingWriter {
            inner: wal_file,
            hasher: &mut hasher,
        };
        match opened.stream_optional_file_to_writer(
            domain,
            &format!("{relative_path}-wal"),
            &mut hw,
        )? {
            Some(written) => {
                hw.flush()?;
                written > 0
            }
            None => {
                drop(hw);
                let _ = fs::remove_file(&wal_path);
                false
            }
        }
    };

    let shm_path = tmp_dir.path().join("store.sqlite-shm");
    {
        let mut shm_file = open_mode_600(&shm_path)?;
        match opened.stream_optional_file_to_writer(
            domain,
            &format!("{relative_path}-shm"),
            &mut shm_file,
        )? {
            Some(_) => shm_file.flush()?,
            None => {
                drop(shm_file);
                let _ = fs::remove_file(&shm_path);
            }
        }
    }

    let digest = format!("{:x}", hasher.finalize());

    let conn = if has_wal {
        // SQLite requires write access on the throwaway temp copy to build/map `-shm` during WAL
        // replay; `PRAGMA query_only = ON` still blocks any write statements.
        let c = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let _ = c.execute_batch("PRAGMA query_only = ON;");
        c
    } else {
        open_sqlite_readonly(&db_path)?
    };
    f(&conn, &digest).map(Some)
}

fn format_source_err(err: &AppError) -> String {
    match err.detail.as_deref() {
        Some(d) if !d.trim().is_empty() => format!("{}: {} ({})", err.code, err.message, d.trim()),
        _ => format!("{}: {}", err.code, err.message),
    }
}

/// Inspect an opened backup to assemble the Messages & Records overview.
/// Distinguishes sources genuinely absent from `Manifest.db` (omitted / 0) from sources whose
/// database or WAL/SHM failed to read, decrypt, or parse (recorded in `source_errors` while all
/// other readable sources remain accessible).
pub fn load_messages_overview(
    opened: &OpenedBackup,
    snapshot_id: &str,
    snapshot_at: i64,
) -> Result<IphoneMessagesOverview, AppError> {
    let mut counts = BTreeMap::new();
    let mut source_errors = BTreeMap::new();
    let mut threads = Vec::new();
    let mut calls = Vec::new();
    let mut voicemails = Vec::new();
    let mut notes = Vec::new();

    match with_backup_sqlite_optional(opened, "HomeDomain", "Library/SMS/sms.db", |conn, _| {
        parse_sms_threads_conn(conn)
    }) {
        Ok(Some((sms_total, mut sms_threads))) => {
            counts.insert("imessage".into(), sms_total);
            threads.append(&mut sms_threads);
        }
        Ok(None) => {}
        Err(err) => {
            source_errors.insert("imessage".into(), format_source_err(&err));
        }
    }

    match with_backup_sqlite_optional(
        opened,
        "AppDomainGroup-group.net.whatsapp.WhatsApp.shared",
        "ChatStorage.sqlite",
        |conn, _| parse_whatsapp_threads_conn(conn),
    ) {
        Ok(Some((wa_total, mut wa_threads))) => {
            counts.insert("whatsapp".into(), wa_total);
            threads.append(&mut wa_threads);
        }
        Ok(None) => {}
        Err(err) => {
            source_errors.insert("whatsapp".into(), format_source_err(&err));
        }
    }

    match with_backup_sqlite_optional(
        opened,
        "HomeDomain",
        "Library/CallHistoryDB/CallHistory.storedata",
        |conn, _| parse_call_history_conn(conn),
    ) {
        Ok(Some(parsed_calls)) => {
            counts.insert("calls".into(), parsed_calls.len() as u64);
            calls = parsed_calls;
        }
        Ok(None) => {}
        Err(err) => {
            source_errors.insert("calls".into(), format_source_err(&err));
        }
    }

    match opened.list_files("HomeDomain", Some("Library/Voicemail/"), 200) {
        Ok(vm_files) => {
            for f in vm_files {
                if f.relative_path.ends_with(".amr") || f.relative_path.ends_with(".m4a") {
                    voicemails.push(IphoneVoicemailItem {
                        id: f.file_id.clone(),
                        sender: f
                            .relative_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&f.relative_path)
                            .to_owned(),
                        recorded_at: f.modified_at.unwrap_or(snapshot_at),
                        duration_secs: (f.size_bytes / 1600).max(1),
                        filename: f.relative_path,
                        size_bytes: f.size_bytes,
                    });
                }
            }
            counts.insert("voicemail".into(), voicemails.len() as u64);
        }
        Err(err) => {
            source_errors.insert("voicemail".into(), format_source_err(&err));
        }
    }

    match with_backup_sqlite_optional(
        opened,
        "AppDomainGroup-group.com.apple.notes",
        "Library/Notes/NoteStore.sqlite",
        |conn, _| parse_notes_conn(conn),
    ) {
        Ok(Some(parsed_notes)) => {
            counts.insert("notes".into(), parsed_notes.len() as u64);
            notes = parsed_notes;
        }
        Ok(None) => {}
        Err(err) => {
            source_errors.insert("notes".into(), format_source_err(&err));
        }
    }

    Ok(IphoneMessagesOverview {
        snapshot_id: snapshot_id.to_owned(),
        snapshot_at,
        encrypted: opened.encrypted,
        counts,
        source_errors,
        threads,
        calls,
        voicemails,
        notes,
    })
}

/// Load full chronological messages for one thread from `sms.db` or `ChatStorage.sqlite`.
pub fn load_thread_messages(
    opened: &OpenedBackup,
    source: IphoneMessageSource,
    thread_id: &str,
) -> Result<(Vec<IphoneMessageItem>, String), AppError> {
    match source {
        IphoneMessageSource::Imessage => with_backup_sqlite_optional(
            opened,
            "HomeDomain",
            "Library/SMS/sms.db",
            |conn, digest| {
                let msgs = parse_sms_thread_items_conn(conn, thread_id)?;
                Ok((msgs, digest.to_owned()))
            },
        )?
        .ok_or_else(|| AppError::new("E_NOT_FOUND", "backup_file_not_found")),
        IphoneMessageSource::Whatsapp => with_backup_sqlite_optional(
            opened,
            "AppDomainGroup-group.net.whatsapp.WhatsApp.shared",
            "ChatStorage.sqlite",
            |conn, digest| {
                let msgs = parse_whatsapp_thread_items_conn(conn, thread_id)?;
                Ok((msgs, digest.to_owned()))
            },
        )?
        .ok_or_else(|| AppError::new("E_NOT_FOUND", "backup_file_not_found")),
        _ => Ok((Vec::new(), String::new())),
    }
}

fn parse_sms_threads_conn(conn: &Connection) -> Result<(u64, Vec<IphoneMessageThread>), AppError> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM message", [], |r| r.get(0))?;
    let has_attr_body = table_has_column(conn, "message", "attributedBody");
    let mut stmt = conn.prepare(
        "SELECT c.ROWID,
                COALESCE(NULLIF(c.display_name, ''), NULLIF(c.chat_identifier, ''), 'Unknown'),
                COALESCE(c.chat_identifier, ''),
                COUNT(cmj.message_id),
                COALESCE(MAX(m.date), 0)
         FROM chat c
         LEFT JOIN chat_message_join cmj ON cmj.chat_id = c.ROWID
         LEFT JOIN message m ON m.ROWID = cmj.message_id
         GROUP BY c.ROWID
         ORDER BY MAX(m.date) DESC
         LIMIT 200",
    )?;
    let rows = stmt.query_map([], |r| {
        let row_id: i64 = r.get(0)?;
        let title: String = r.get(1)?;
        let handle: String = r.get(2)?;
        let cnt: i64 = r.get(3)?;
        let last_raw: i64 = r.get(4)?;
        Ok(IphoneMessageThread {
            id: format!("sms:{row_id}"),
            source: IphoneMessageSource::Imessage,
            title,
            handle,
            snippet: String::new(),
            last_at: apple_timestamp_to_unix(last_raw),
            message_count: cnt.max(0) as u64,
            attachment_count: 0,
        })
    })?;
    let mut threads: Vec<IphoneMessageThread> = rows.collect::<Result<Vec<_>, _>>()?;
    for t in &mut threads {
        if let Some(id_str) = t.id.strip_prefix("sms:")
            && let Ok(cid) = id_str.parse::<i64>()
        {
            if has_attr_body {
                if let Ok((txt, blob)) = conn.query_row(
                    "SELECT m.text, m.attributedBody FROM message m
                     JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
                     WHERE cmj.chat_id = ?1 ORDER BY m.date DESC, m.ROWID DESC LIMIT 1",
                    [cid],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<Vec<u8>>>(1)?,
                        ))
                    },
                ) {
                    t.snippet = resolve_sms_body(txt, blob);
                }
            } else if let Ok(txt) = conn.query_row(
                "SELECT m.text FROM message m
                 JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
                 WHERE cmj.chat_id = ?1 ORDER BY m.date DESC, m.ROWID DESC LIMIT 1",
                [cid],
                |r| r.get::<_, Option<String>>(0),
            ) {
                t.snippet = txt.unwrap_or_default();
            }
        }
    }
    Ok((total.max(0) as u64, threads))
}

fn parse_sms_thread_items_conn(
    conn: &Connection,
    thread_id: &str,
) -> Result<Vec<IphoneMessageItem>, AppError> {
    let cid: i64 = thread_id
        .strip_prefix("sms:")
        .unwrap_or(thread_id)
        .parse()
        .map_err(|_| AppError::new("E_INVALID_ARG", "invalid_thread_id"))?;
    let has_attr_body = table_has_column(conn, "message", "attributedBody");
    if has_attr_body {
        let mut stmt = conn.prepare(
            "SELECT m.ROWID, COALESCE(m.is_from_me, 0), COALESCE(h.id, ''), m.text, m.attributedBody,
                    COALESCE(m.date, 0), COALESCE(m.is_read, 0)
             FROM message m
             JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
             LEFT JOIN handle h ON h.ROWID = m.handle_id
             WHERE cmj.chat_id = ?1
             ORDER BY m.date ASC, m.ROWID ASC",
        )?;
        let rows = stmt.query_map([cid], |r| {
            let txt: Option<String> = r.get(3)?;
            let blob: Option<Vec<u8>> = r.get(4)?;
            Ok(IphoneMessageItem {
                id: format!("m:{}", r.get::<_, i64>(0)?),
                from_me: r.get::<_, i64>(1)? != 0,
                sender: r.get(2)?,
                text: resolve_sms_body(txt, blob),
                sent_at: apple_timestamp_to_unix(r.get(5)?),
                is_read: r.get::<_, i64>(6)? != 0,
                attachment_name: None,
                attachment_size: None,
            })
        })?;
        return Ok(rows.collect::<Result<Vec<_>, _>>()?);
    }

    let mut stmt = conn.prepare(
        "SELECT m.ROWID, COALESCE(m.is_from_me, 0), COALESCE(h.id, ''), COALESCE(m.text, ''),
                COALESCE(m.date, 0), COALESCE(m.is_read, 0)
         FROM message m
         JOIN chat_message_join cmj ON cmj.message_id = m.ROWID
         LEFT JOIN handle h ON h.ROWID = m.handle_id
         WHERE cmj.chat_id = ?1
         ORDER BY m.date ASC, m.ROWID ASC",
    )?;
    let rows = stmt.query_map([cid], |r| {
        Ok(IphoneMessageItem {
            id: format!("m:{}", r.get::<_, i64>(0)?),
            from_me: r.get::<_, i64>(1)? != 0,
            sender: r.get(2)?,
            text: r.get(3)?,
            sent_at: apple_timestamp_to_unix(r.get(4)?),
            is_read: r.get::<_, i64>(5)? != 0,
            attachment_name: None,
            attachment_size: None,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn parse_whatsapp_threads_conn(
    conn: &Connection,
) -> Result<(u64, Vec<IphoneMessageThread>), AppError> {
    let total: i64 = conn.query_row("SELECT COUNT(*) FROM ZWAMESSAGE", [], |r| r.get(0))?;
    let has_last_text = table_has_column(conn, "ZWACHATSESSION", "ZLASTMESSAGETEXT");
    let snippet_sql = if has_last_text {
        "COALESCE(NULLIF(s.ZLASTMESSAGETEXT, ''), (SELECT COALESCE(m.ZTEXT, '') FROM ZWAMESSAGE m WHERE m.ZCHATSESSION = s.Z_PK AND m.ZTEXT IS NOT NULL AND m.ZTEXT != '' ORDER BY m.ZMESSAGEDATE DESC LIMIT 1), '')"
    } else {
        "COALESCE((SELECT COALESCE(m.ZTEXT, '') FROM ZWAMESSAGE m WHERE m.ZCHATSESSION = s.Z_PK AND m.ZTEXT IS NOT NULL AND m.ZTEXT != '' ORDER BY m.ZMESSAGEDATE DESC LIMIT 1), '')"
    };
    let sql = format!(
        "SELECT s.Z_PK,
                COALESCE(NULLIF(s.ZPARTNERNAME, ''), NULLIF(s.ZCONTACTJID, ''), 'Unknown'),
                COALESCE(s.ZCONTACTJID, ''),
                COALESCE(s.ZMESSAGECOUNTER, 0),
                COALESCE(s.ZLASTMESSAGEDATE, 0),
                {snippet_sql}
         FROM ZWACHATSESSION s ORDER BY s.ZLASTMESSAGEDATE DESC LIMIT 200"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        let pk: i64 = r.get(0)?;
        let last_f: f64 = r.get(4)?;
        Ok(IphoneMessageThread {
            id: format!("wa:{pk}"),
            source: IphoneMessageSource::Whatsapp,
            title: r.get(1)?,
            handle: r.get(2)?,
            snippet: r.get(5)?,
            last_at: apple_timestamp_to_unix(last_f as i64),
            message_count: r.get::<_, i64>(3)?.max(0) as u64,
            attachment_count: 0,
        })
    })?;
    Ok((total.max(0) as u64, rows.collect::<Result<Vec<_>, _>>()?))
}

fn parse_whatsapp_thread_items_conn(
    conn: &Connection,
    thread_id: &str,
) -> Result<Vec<IphoneMessageItem>, AppError> {
    let pk: i64 = thread_id
        .strip_prefix("wa:")
        .unwrap_or(thread_id)
        .parse()
        .map_err(|_| AppError::new("E_INVALID_ARG", "invalid_wa_thread"))?;
    let mut stmt = conn.prepare(
        "SELECT Z_PK, COALESCE(ZISFROMME, 0), COALESCE(ZFROMJID, ''), COALESCE(ZTEXT, ''), COALESCE(ZMESSAGEDATE, 0)
         FROM ZWAMESSAGE WHERE ZCHATSESSION = ?1 ORDER BY ZMESSAGEDATE ASC",
    )?;
    let rows = stmt.query_map([pk], |r| {
        let ts: f64 = r.get(4)?;
        Ok(IphoneMessageItem {
            id: format!("wm:{}", r.get::<_, i64>(0)?),
            from_me: r.get::<_, i64>(1)? != 0,
            sender: r.get(2)?,
            text: r.get(3)?,
            sent_at: apple_timestamp_to_unix(ts as i64),
            is_read: true,
            attachment_name: None,
            attachment_size: None,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn sqlite_text_or_blob(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => String::new(),
        ValueRef::Text(b) | ValueRef::Blob(b) => {
            String::from_utf8_lossy(b).trim_end_matches('\0').to_owned()
        }
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(f) => f.to_string(),
    }
}

fn parse_call_history_conn(conn: &Connection) -> Result<Vec<IphoneCallRecord>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT Z_PK, ZADDRESS, COALESCE(ZORIGINATED, 0), COALESCE(ZANSWERED, 0),
                COALESCE(ZDATE, 0), COALESCE(ZDURATION, 0)
         FROM ZCALLRECORD ORDER BY ZDATE DESC LIMIT 500",
    )?;
    let rows = stmt.query_map([], |r| {
        // Real iOS `CallHistory.storedata` often stores `ZADDRESS` as a UTF-8 `BLOB` rather than `TEXT`.
        let addr = sqlite_text_or_blob(r.get_ref(1)?);
        let originated: i64 = r.get(2)?;
        let answered: i64 = r.get(3)?;
        let date: f64 = r.get(4)?;
        let dur: f64 = r.get(5)?;
        let direction = if originated != 0 {
            IphoneCallDirection::Outgoing
        } else if answered != 0 {
            IphoneCallDirection::Incoming
        } else {
            IphoneCallDirection::Missed
        };
        Ok(IphoneCallRecord {
            id: format!("call:{}", r.get::<_, i64>(0)?),
            contact: addr.clone(),
            address: addr,
            direction,
            started_at: apple_timestamp_to_unix(date as i64),
            duration_secs: dur.max(0.0) as u64,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn parse_notes_conn(conn: &Connection) -> Result<Vec<IphoneNoteItem>, AppError> {
    let mut stmt = conn.prepare(
        "SELECT Z_PK, COALESCE(ZTITLE1, 'Untitled'), COALESCE(ZSNIPPET, ''), COALESCE(ZMODIFICATIONDATE1, 0)
         FROM ZICCLOUDSYNCINGOBJECT WHERE ZTITLE1 IS NOT NULL ORDER BY ZMODIFICATIONDATE1 DESC LIMIT 300",
    )?;
    let rows = stmt.query_map([], |r| {
        let ts: f64 = r.get(3)?;
        Ok(IphoneNoteItem {
            id: format!("note:{}", r.get::<_, i64>(0)?),
            title: r.get(1)?,
            snippet: r.get(2)?,
            updated_at: apple_timestamp_to_unix(ts as i64),
            folder: "Notes".into(),
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn write_export_file_safe(
    output_path: &Path,
    expected_ext: &str,
    payload: &[u8],
) -> Result<(), AppError> {
    let ext_ok = output_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(expected_ext));
    if !ext_ok {
        return Err(AppError::new("E_INVALID_ARG", "export_extension_mismatch"));
    }
    let Some(parent) = output_path.parent() else {
        return Err(AppError::new("E_INVALID_ARG", "export_parent_missing"));
    };
    let Some(file_name) = output_path.file_name() else {
        return Err(AppError::new("E_INVALID_ARG", "export_filename_missing"));
    };
    let canon_parent =
        ensure_dir_chain_no_symlink(parent, "export_symlink_blocked", "export_parent_not_dir")?;
    let final_target = canon_parent.join(file_name);
    if let Ok(meta) = fs::symlink_metadata(&final_target) {
        if meta.file_type().is_symlink() {
            return Err(AppError::new("E_INVALID_ARG", "export_symlink_blocked"));
        }
        return Err(AppError::new("E_CONFLICT", "export_target_exists")
            .with_detail(final_target.display().to_string()));
    }

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut out = opts.open(&final_target).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            AppError::new("E_CONFLICT", "export_target_exists")
                .with_detail(final_target.display().to_string())
        } else {
            AppError::from(e)
        }
    })?;
    if let Err(err) = out.write_all(payload).and_then(|()| out.sync_all()) {
        drop(out);
        let _ = fs::remove_file(&final_target);
        return Err(err.into());
    }
    Ok(())
}

/// Export conversation messages to CSV (with UTF-8 BOM), standalone HTML, or Unicode-preserving wrapped PDF.
/// Enforces mount guard, matching extension, symlink rejection, and non-overwriting creation (`O_NOFOLLOW`).
#[allow(clippy::too_many_arguments)]
pub fn export_messages(
    title: &str,
    device_name: &str,
    backup_at: i64,
    source_sha256: &str,
    items: &[IphoneMessageItem],
    format: IphoneMessageExportFormat,
    output_path: &Path,
    include_source_header: bool,
) -> Result<IphoneMessageExportResult, AppError> {
    let page_count = match format {
        IphoneMessageExportFormat::Csv => {
            let mut buf = String::from("\u{FEFF}timestamp,direction,sender,text,attachment\n");
            for m in items {
                let ts = format_utc(m.sent_at);
                let dir = if m.from_me { "sent" } else { "received" };
                buf.push_str(&format!(
                    "{},{},{},{},{}\n",
                    csv_escape(&ts),
                    dir,
                    csv_escape(&m.sender),
                    csv_escape(&m.text),
                    csv_escape(m.attachment_name.as_deref().unwrap_or(""))
                ));
            }
            write_export_file_safe(output_path, "csv", buf.as_bytes())?;
            1
        }
        IphoneMessageExportFormat::Html => {
            let mut html = String::from(
                "<!DOCTYPE html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><style>\
                body{font-family:-apple-system,PingFang SC,sans-serif;max-width:780px;margin:24px auto;padding:0 16px;color:#18181b;background:#fafafa}\
                .meta{font-size:12px;color:#52525b;border-bottom:1px solid #e4e4e7;padding-bottom:10px;margin-bottom:16px}\
                .row{display:flex;flex-direction:column;margin:8px 0}.me{align-items:flex-end}.them{align-items:flex-start}\
                .b{max-width:76%;padding:9px 13px;border-radius:12px;font-size:14px;line-height:1.5;white-space:pre-wrap;word-break:break-word}\
                .me .b{background:#2563eb;color:#fff}.them .b{background:#e4e4e7;color:#18181b}\
                .t{font-size:11px;color:#71717a;margin-top:3px}</style></head><body>",
            );
            html.push_str(&format!("<h2>{}</h2>", html_escape(title)));
            if include_source_header {
                html.push_str(&format!(
                    "<div class=\"meta\">Device: {} · Backup: {} · Source SHA-256: {} · Exported by OpenNavo (informational archive, not a forensic certification).</div>",
                    html_escape(device_name),
                    format_utc(backup_at),
                    html_escape(source_sha256)
                ));
            }
            for m in items {
                let cls = if m.from_me { "me" } else { "them" };
                html.push_str(&format!(
                    "<div class=\"row {cls}\"><div class=\"b\">{}</div><div class=\"t\">{}</div></div>",
                    html_escape(&m.text),
                    format_utc(m.sent_at)
                ));
            }
            html.push_str("</body></html>");
            write_export_file_safe(output_path, "html", html.as_bytes())?;
            1
        }
        IphoneMessageExportFormat::Pdf => {
            let (pdf, pages) = render_lossless_pdf(
                title,
                device_name,
                backup_at,
                source_sha256,
                items,
                include_source_header,
            )?;
            write_export_file_safe(output_path, "pdf", &pdf)?;
            pages
        }
    };

    Ok(IphoneMessageExportResult {
        output_path: output_path.display().to_string(),
        format,
        record_count: items.len() as u64,
        source_sha256: source_sha256.to_owned(),
        page_count,
    })
}

fn format_utc(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| ts.to_string())
}

fn csv_escape(s: &str) -> String {
    // Guard against spreadsheet formula injection (`=`, `+`, `-`, `@`, `\t`, `\r`, or leading spaces + formula).
    let dangerous = s.starts_with(['=', '+', '-', '@', '\t', '\r'])
        || s.trim_start().starts_with(['=', '+', '-', '@']);
    let guarded;
    let value = if dangerous {
        guarded = format!("'{s}");
        guarded.as_str()
    } else {
        s
    };
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Wrap text into display-column-bounded lines without EVER truncating or replacing Unicode characters.
fn wrap_unicode_lines(text: &str, max_cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let cleaned = raw_line.trim_end_matches('\r');
        if cleaned.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cols = 0usize;
        for ch in cleaned.chars() {
            if ch.is_control() && ch != '\t' {
                continue;
            }
            let width = if ch.is_ascii() { 1 } else { 2 };
            if cols + width > max_cols && !cur.is_empty() {
                out.push(cur);
                cur = String::new();
                cols = 0;
            }
            if ch == '\t' {
                cur.push_str("  ");
                cols += 2;
            } else {
                cur.push(ch);
                cols += width;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn build_wrapped_transcript(
    title: &str,
    device_name: &str,
    backup_at: i64,
    source_sha256: &str,
    items: &[IphoneMessageItem],
    include_source_header: bool,
) -> Vec<String> {
    let max_cols = 82usize;
    let mut lines = Vec::new();
    lines.extend(wrap_unicode_lines(
        &format!("OpenNavo Archive: {title}"),
        max_cols,
    ));
    if include_source_header {
        let short_hash: String = source_sha256.chars().take(16).collect();
        lines.extend(wrap_unicode_lines(
            &format!(
                "Source: {device_name} | Backup: {} | SHA-256: {short_hash} | Informational archive only",
                format_utc(backup_at)
            ),
            max_cols,
        ));
    }
    lines.push("-".repeat(72));
    for m in items {
        let who = if m.from_me {
            "Me"
        } else if !m.sender.trim().is_empty() {
            m.sender.as_str()
        } else {
            "Contact"
        };
        let header = format!("[{}] {who}:", format_utc(m.sent_at));
        lines.extend(wrap_unicode_lines(&header, max_cols));
        for body_line in wrap_unicode_lines(&m.text, max_cols.saturating_sub(2)) {
            lines.push(format!("  {body_line}"));
        }
        if let Some(att) = m.attachment_name.as_deref() {
            lines.extend(wrap_unicode_lines(
                &format!("  [Attachment: {att}]"),
                max_cols,
            ));
        }
    }
    lines
}

#[cfg(target_os = "macos")]
mod coretext_pdf {
    use crate::AppError;
    use std::ffi::c_void;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CT_FONT_UI_FONT_USER: u32 = 0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGAffineTransform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CFRange {
        location: isize,
        length: isize,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: usize;
        static kCFTypeDictionaryValueCallBacks: usize;

        fn CFRelease(cf: *const c_void);
        fn CFDataCreateMutable(allocator: *const c_void, capacity: isize) -> *mut c_void;
        fn CFDataGetLength(the_data: *const c_void) -> isize;
        fn CFDataGetBytePtr(the_data: *const c_void) -> *const u8;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> *const c_void;
        fn CFStringGetLength(the_string: *const c_void) -> isize;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const usize,
            value_callbacks: *const usize,
        ) -> *const c_void;
        fn CFAttributedStringCreate(
            alloc: *const c_void,
            str_ref: *const c_void,
            attributes: *const c_void,
        ) -> *const c_void;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDataConsumerCreateWithCFData(data: *mut c_void) -> *const c_void;
        fn CGPDFContextCreate(
            consumer: *const c_void,
            media_box: *const CGRect,
            auxiliary_info: *const c_void,
        ) -> *const c_void;
        fn CGPDFContextBeginPage(context: *const c_void, page_info: *const c_void);
        fn CGPDFContextEndPage(context: *const c_void);
        fn CGPDFContextClose(context: *const c_void);
        fn CGContextSetTextMatrix(context: *const c_void, t: CGAffineTransform);
        fn CGPathCreateWithRect(rect: CGRect, transform: *const CGAffineTransform)
        -> *const c_void;
    }

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        static kCTFontAttributeName: *const c_void;

        fn CTFontCreateUIFontForLanguage(
            ui_type: u32,
            size: f64,
            language: *const c_void,
        ) -> *const c_void;
        fn CTFramesetterCreateWithAttributedString(attr_string: *const c_void) -> *const c_void;
        fn CTFramesetterCreateFrame(
            framesetter: *const c_void,
            string_range: CFRange,
            path: *const c_void,
            frame_attributes: *const c_void,
        ) -> *const c_void;
        fn CTFrameGetVisibleStringRange(frame: *const c_void) -> CFRange;
        fn CTFrameDraw(frame: *const c_void, context: *const c_void);
    }

    struct CfGuard(*const c_void);

    impl CfGuard {
        fn wrap(ptr: *const c_void, label: &'static str) -> Result<Self, AppError> {
            if ptr.is_null() {
                Err(AppError::new("E_UNKNOWN", label))
            } else {
                Ok(Self(ptr))
            }
        }

        fn as_ptr(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    /// Render arbitrary UTF-8 text (including CJK, Emoji, RTL Arabic/Hebrew, combining marks,
    /// and multi-page wrapping) into a standards-compliant PDF using Apple's native CoreText +
    /// CoreGraphics engine. In-process, zero temp files, zero `cupsfilter` astral-plane truncation.
    pub fn render_unicode_pdf(text: &str) -> Result<(Vec<u8>, u32), AppError> {
        let raw_data = unsafe { CFDataCreateMutable(std::ptr::null(), 0) };
        let pdf_data = CfGuard::wrap(raw_data.cast(), "pdf_cfdata_alloc_failed")?;
        let consumer = CfGuard::wrap(
            unsafe { CGDataConsumerCreateWithCFData(raw_data) },
            "pdf_consumer_failed",
        )?;

        let media_box = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 612.0,
                height: 792.0,
            },
        };
        let text_rect = CGRect {
            origin: CGPoint { x: 42.0, y: 42.0 },
            size: CGSize {
                width: 528.0,
                height: 708.0,
            },
        };
        let identity = CGAffineTransform {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };

        let ctx = CfGuard::wrap(
            unsafe { CGPDFContextCreate(consumer.as_ptr(), &media_box, std::ptr::null()) },
            "pdf_context_failed",
        )?;

        let cf_str = CfGuard::wrap(
            unsafe {
                CFStringCreateWithBytes(
                    std::ptr::null(),
                    text.as_ptr(),
                    text.len() as isize,
                    K_CF_STRING_ENCODING_UTF8,
                    0,
                )
            },
            "pdf_cfstring_failed",
        )?;
        let total_utf16_len = unsafe { CFStringGetLength(cf_str.as_ptr()) };

        let font = CfGuard::wrap(
            unsafe {
                CTFontCreateUIFontForLanguage(K_CT_FONT_UI_FONT_USER, 10.0, std::ptr::null())
            },
            "pdf_ctfont_failed",
        )?;
        let keys = [unsafe { kCTFontAttributeName }];
        let vals = [font.as_ptr()];
        let attrs = CfGuard::wrap(
            unsafe {
                CFDictionaryCreate(
                    std::ptr::null(),
                    keys.as_ptr(),
                    vals.as_ptr(),
                    1,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
                )
            },
            "pdf_attrs_failed",
        )?;
        let attr_str = CfGuard::wrap(
            unsafe { CFAttributedStringCreate(std::ptr::null(), cf_str.as_ptr(), attrs.as_ptr()) },
            "pdf_attr_string_failed",
        )?;
        let framesetter = CfGuard::wrap(
            unsafe { CTFramesetterCreateWithAttributedString(attr_str.as_ptr()) },
            "pdf_framesetter_failed",
        )?;

        let mut page_count = 0u32;
        let mut cursor: isize = 0;

        if total_utf16_len == 0 {
            unsafe {
                CGPDFContextBeginPage(ctx.as_ptr(), std::ptr::null());
                CGPDFContextEndPage(ctx.as_ptr());
            }
            page_count = 1;
        } else {
            while cursor < total_utf16_len {
                let path = CfGuard::wrap(
                    unsafe { CGPathCreateWithRect(text_rect, std::ptr::null()) },
                    "pdf_cgpath_failed",
                )?;
                let range = CFRange {
                    location: cursor,
                    length: 0,
                };
                let frame = CfGuard::wrap(
                    unsafe {
                        CTFramesetterCreateFrame(
                            framesetter.as_ptr(),
                            range,
                            path.as_ptr(),
                            std::ptr::null(),
                        )
                    },
                    "pdf_ctframe_failed",
                )?;
                let visible = unsafe { CTFrameGetVisibleStringRange(frame.as_ptr()) };
                if visible.length <= 0 {
                    return Err(AppError::new("E_UNKNOWN", "pdf_pagination_stalled"));
                }
                unsafe {
                    CGPDFContextBeginPage(ctx.as_ptr(), std::ptr::null());
                    CGContextSetTextMatrix(ctx.as_ptr(), identity);
                    CTFrameDraw(frame.as_ptr(), ctx.as_ptr());
                    CGPDFContextEndPage(ctx.as_ptr());
                }
                cursor += visible.length;
                page_count = page_count.saturating_add(1);
            }
        }

        unsafe { CGPDFContextClose(ctx.as_ptr()) };
        drop(ctx);
        drop(consumer);

        let len = unsafe { CFDataGetLength(pdf_data.as_ptr()) };
        let ptr = unsafe { CFDataGetBytePtr(pdf_data.as_ptr()) };
        if len <= 0 || ptr.is_null() {
            return Err(AppError::new("E_UNKNOWN", "pdf_empty_output"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec();
        if !bytes.starts_with(b"%PDF-") {
            return Err(AppError::new("E_UNKNOWN", "pdf_invalid_header"));
        }
        Ok((bytes, page_count.max(1)))
    }
}

/// Render a lossless wrapped PDF preserving full message text and Unicode characters:
/// - On macOS, uses native CoreText + CoreGraphics (`CTFramesetter` + `CGPDFContext`), supporting
///   full Unicode (CJK, Emoji, RTL Arabic/Hebrew, combining marks, multi-page wrapping) without
///   `cupsfilter`'s astral-plane truncation bugs.
/// - On non-macOS hosts, falls back to the pure-Rust wrapped multi-page PDF 1.4 generator ONLY
///   when all lines are printable ASCII; otherwise fails explicitly instead of corrupting Unicode.
fn render_lossless_pdf(
    title: &str,
    device_name: &str,
    backup_at: i64,
    source_sha256: &str,
    items: &[IphoneMessageItem],
    include_source_header: bool,
) -> Result<(Vec<u8>, u32), AppError> {
    let lines = build_wrapped_transcript(
        title,
        device_name,
        backup_at,
        source_sha256,
        items,
        include_source_header,
    );

    #[cfg(target_os = "macos")]
    {
        let mut full_text = lines.join("\n");
        full_text.push('\n');
        coretext_pdf::render_unicode_pdf(&full_text)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let has_non_ascii = lines.iter().any(|l| !l.is_ascii());
        if has_non_ascii {
            return Err(
                AppError::new("E_UNSUPPORTED", "pdf_unicode_renderer_unavailable").with_detail(
                    "Unicode PDF renderer is unavailable on this platform; export as lossless HTML or CSV instead.",
                ),
            );
        }
        Ok(render_ascii_wrapped_pdf(&lines))
    }
}

/// Pure-Rust multi-page wrapped PDF 1.4 generator for ASCII-only transcripts (ZERO truncation).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn render_ascii_wrapped_pdf(lines: &[String]) -> (Vec<u8>, u32) {
    let per_page = 42usize;
    let chunks: Vec<&[String]> = if lines.is_empty() {
        vec![&[]]
    } else {
        lines.chunks(per_page).collect()
    };
    let page_count = chunks.len() as u32;

    let mut objects: Vec<String> = Vec::new();
    let page_obj_ids: Vec<usize> = (0..chunks.len()).map(|i| 4 + i * 2).collect();
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
    let kids = page_obj_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objects.push(format!(
        "<< /Type /Pages /Count {} /Kids [ {kids} ] >>",
        chunks.len()
    ));
    objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".into());

    for (idx, chunk) in chunks.iter().enumerate() {
        let content_id = 5 + idx * 2;
        let mut stream = String::from("BT /F1 9 Tf 42 760 Td 14 TL\n");
        for line in *chunk {
            let escaped = line
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            stream.push_str(&format!("({escaped}) Tj T*\n"));
        }
        stream.push_str("ET\n");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}endstream",
            stream.len()
        ));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    for (idx, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{obj}\nendobj\n", idx + 1).as_bytes());
    }
    let xref_pos = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    (out, page_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_typedstream_nsstring(text: &str) -> Vec<u8> {
        let bytes = text.as_bytes();
        let mut blob = Vec::new();
        blob.extend_from_slice(b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+");
        if bytes.len() < 0x80 {
            blob.push(bytes.len() as u8);
        } else {
            blob.push(0x81);
            blob.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        }
        blob.extend_from_slice(bytes);
        blob.extend_from_slice(b"\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00");
        blob
    }

    #[test]
    fn apple_timestamp_handles_seconds_and_nanoseconds() {
        assert_eq!(apple_timestamp_to_unix(0), 0);
        assert_eq!(apple_timestamp_to_unix(631_152_000), 1_609_459_200);
        assert_eq!(
            apple_timestamp_to_unix(631_152_000_000_000_000),
            1_609_459_200
        );
    }

    #[test]
    fn sms_attributed_body_is_extracted_when_text_is_null() {
        let short_msg = "你好，这是 iOS 16+ attributedBody 短消息";
        let short_blob = build_typedstream_nsstring(short_msg);
        assert_eq!(
            extract_attributed_body_text(&short_blob).as_deref(),
            Some(short_msg)
        );

        let long_msg = "这是一条超过 128 字节的超长中文与英文混合消息，用于验证 typedstream 0x81 双字节长度编码能够完整无损解析，并且不会丢失任何字符。".repeat(2);
        assert!(long_msg.len() > 128);
        let long_blob = build_typedstream_nsstring(&long_msg);
        assert_eq!(
            extract_attributed_body_text(&long_blob).as_deref(),
            Some(long_msg.as_str())
        );

        // Real macOS Foundation `NSArchiver` output for `NSAttributedString` whose body contains
        // `"NSMutableString +!..."` — substring scanners falsely match inside the user text!
        let decode_hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let real_foundation_hex = "040b73747265616d747970656481e803840140848484124e5341747472696275746564537472696e67008484084e534f626a656374008592848484084e53537472696e67019484012b474578616d706c65204e534d757461626c65537472696e67202b216162636465666768696a6b6c6d6e6f707172737475767778797a3031323334353637383920617070656e64656486840269490147928484840c4e5344696374696f6e6172790094840169008686";
        let real_foundation_blob = decode_hex(real_foundation_hex);
        assert_eq!(
            extract_attributed_body_text(&real_foundation_blob).as_deref(),
            Some("Example NSMutableString +!abcdefghijklmnopqrstuvwxyz0123456789 appended")
        );

        // Real macOS Foundation `NSArchiver` output for `NSMutableAttributedString` containing
        // `"Example NSString +!abc"` in the body.
        let real_mut_hex = "040b73747265616d747970656481e803840140848484194e534d757461626c6541747472696275746564537472696e67008484124e5341747472696275746564537472696e67008484084e534f626a6563740085928484840f4e534d757461626c65537472696e67018484084e53537472696e67019584012b164578616d706c65204e53537472696e67202b2161626386840269490116928484840c4e5344696374696f6e6172790095840169008686";
        let real_mut_blob = decode_hex(real_mut_hex);
        assert_eq!(
            extract_attributed_body_text(&real_mut_blob).as_deref(),
            Some("Example NSString +!abc")
        );

        // Unreadable non-empty attributedBody must be distinguished from a truly empty message.
        assert_eq!(
            resolve_sms_body(None, Some(vec![0xDE, 0xAD, 0xBE, 0xEF])),
            "[Unreadable rich message content]"
        );
        assert_eq!(resolve_sms_body(None, None), "");

        // End-to-end SQLite sms.db test with attributedBody column and NULL text.
        let tmp = tempfile::tempdir().unwrap();
        let sms_path = tmp.path().join("sms.db");
        let conn = Connection::open(&sms_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, display_name TEXT, chat_identifier TEXT);
             CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
             CREATE TABLE message (ROWID INTEGER PRIMARY KEY, is_from_me INTEGER, handle_id INTEGER, text TEXT, attributedBody BLOB, date INTEGER, is_read INTEGER);
             CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
             INSERT INTO chat(ROWID, display_name, chat_identifier) VALUES (1, 'Alice', '+8613800000000');
             INSERT INTO message(ROWID, is_from_me, handle_id, text, attributedBody, date, is_read) VALUES (10, 0, NULL, NULL, ?1, 700000000, 1);
             INSERT INTO chat_message_join(chat_id, message_id) VALUES (1, 10);",
        )
        .unwrap();
        conn.execute(
            "UPDATE message SET attributedBody = ?1 WHERE ROWID = 10",
            [&short_blob],
        )
        .unwrap();
        let (total, threads) = parse_sms_threads_conn(&conn).unwrap();
        assert_eq!(total, 1);
        assert_eq!(threads[0].snippet, short_msg);
        let items = parse_sms_thread_items_conn(&conn, "sms:1").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, short_msg);
    }

    #[test]
    fn wal_committed_records_are_read_from_backup_sqlite() {
        let tmp = tempfile::tempdir().unwrap();
        // Build a WAL-mode sms.db where the inserted message lives ONLY in `sms.db-wal`!
        let stage_dir = tmp.path().join("stage");
        fs::create_dir_all(&stage_dir).unwrap();
        let sms_db = stage_dir.join("sms.db");
        let conn = Connection::open(&sms_db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, display_name TEXT, chat_identifier TEXT);
             CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
             CREATE TABLE message (ROWID INTEGER PRIMARY KEY, is_from_me INTEGER, handle_id INTEGER, text TEXT, date INTEGER, is_read INTEGER);
             CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
             INSERT INTO chat(ROWID, display_name, chat_identifier) VALUES (1, 'WAL Contact', 'wal@example.com');
             INSERT INTO message(ROWID, is_from_me, handle_id, text, date, is_read) VALUES (1, 0, NULL, 'Only in WAL journal', 700000000, 1);
             INSERT INTO chat_message_join(chat_id, message_id) VALUES (1, 1);",
        )
        .unwrap();
        let main_bytes = fs::read(&sms_db).unwrap();
        let wal_bytes = fs::read(stage_dir.join("sms.db-wal")).unwrap();
        assert!(!wal_bytes.is_empty());
        drop(conn);

        let backup_dir = tmp.path().join("00008140-WAL");
        fs::create_dir_all(backup_dir.join("aa")).unwrap();
        fs::create_dir_all(backup_dir.join("bb")).unwrap();
        let mut manifest = plist::Dictionary::new();
        manifest.insert("IsEncrypted".into(), plist::Value::Boolean(false));
        plist::to_file_xml(
            backup_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest),
        )
        .unwrap();
        let fid_main = "aa00000000000000000000000000000000000001";
        let fid_wal = "bb00000000000000000000000000000000000002";
        fs::write(backup_dir.join("aa").join(fid_main), &main_bytes).unwrap();
        fs::write(backup_dir.join("bb").join(fid_wal), &wal_bytes).unwrap();

        let mconn = Connection::open(backup_dir.join("Manifest.db")).unwrap();
        mconn
            .execute_batch(
                "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
            )
            .unwrap();
        mconn
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/sms.db', 1, NULL)",
                [fid_main],
            )
            .unwrap();
        mconn
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/sms.db-wal', 1, NULL)",
                [fid_wal],
            )
            .unwrap();
        drop(mconn);

        let opened = OpenedBackup::open(&backup_dir, None).unwrap();
        let ov = load_messages_overview(&opened, "snap-wal", 1_700_000_000).unwrap();
        assert_eq!(ov.counts.get("imessage").copied(), Some(1));
        assert_eq!(ov.threads[0].snippet, "Only in WAL journal");
        let (items, _) =
            load_thread_messages(&opened, IphoneMessageSource::Imessage, "sms:1").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Only in WAL journal");

        // If `sms.db-wal` IS listed in `Manifest.db` but its hashed blob is missing/unreadable:
        // 1) `load_thread_messages` MUST fail explicitly;
        // 2) `load_messages_overview` MUST report `source_errors["imessage"]` (NOT silently display 0)
        //    while genuinely absent sources like `whatsapp` have NO error and readable `notes` still load!
        let fid_notes = "cc00000000000000000000000000000000000003";
        fs::create_dir_all(backup_dir.join("cc")).unwrap();
        let nconn = Connection::open(backup_dir.join("cc").join(fid_notes)).unwrap();
        nconn
            .execute_batch(
                "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, ZTITLE1 TEXT, ZSNIPPET TEXT, ZMODIFICATIONDATE1 REAL);
                 INSERT INTO ZICCLOUDSYNCINGOBJECT(Z_PK, ZTITLE1, ZSNIPPET, ZMODIFICATIONDATE1) VALUES (1, 'Readable Note', 'Still accessible', 780000000);",
            )
            .unwrap();
        drop(nconn);
        let mconn2 = Connection::open(backup_dir.join("Manifest.db")).unwrap();
        mconn2
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'AppDomainGroup-group.com.apple.notes', 'Library/Notes/NoteStore.sqlite', 1, NULL)",
                [fid_notes],
            )
            .unwrap();
        drop(mconn2);

        fs::remove_file(backup_dir.join("bb").join(fid_wal)).unwrap();
        let wal_err =
            load_thread_messages(&opened, IphoneMessageSource::Imessage, "sms:1").unwrap_err();
        assert_eq!(wal_err.code, "E_NOT_FOUND");

        let ov_broken = load_messages_overview(&opened, "snap-wal", 1_700_000_000).unwrap();
        assert!(ov_broken.source_errors.contains_key("imessage"));
        assert!(!ov_broken.source_errors.contains_key("whatsapp")); // genuinely absent -> no error!
        assert!(!ov_broken.source_errors.contains_key("notes"));
        assert_eq!(ov_broken.notes.len(), 1);
        assert_eq!(ov_broken.notes[0].title, "Readable Note");
    }

    #[test]
    fn export_csv_html_and_pdf_produces_valid_files_without_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let long_tail = "TAIL_MARKER_PRESERVED_BEYOND_120_CHARS";
        let long_msg = format!(
            "你好世界：{} {long_tail}",
            "This is a long message body that exceeds 120 characters to verify wrapping. "
                .repeat(3)
        );
        let items = vec![
            IphoneMessageItem {
                id: "1".into(),
                from_me: false,
                sender: "Alice".into(),
                text: "Hello, \"world\"".into(),
                sent_at: 1_700_000_000,
                is_read: true,
                attachment_name: None,
                attachment_size: None,
            },
            IphoneMessageItem {
                id: "2".into(),
                from_me: true,
                sender: "Me".into(),
                text: long_msg,
                sent_at: 1_700_000_060,
                is_read: true,
                attachment_name: None,
                attachment_size: None,
            },
        ];
        let csv_res = export_messages(
            "Alice",
            "iPhone 16 Pro",
            1_700_000_100,
            "abcdef0123456789",
            &items,
            IphoneMessageExportFormat::Csv,
            &tmp.path().join("chat.csv"),
            true,
        )
        .unwrap();
        assert_eq!(csv_res.record_count, 2);
        assert!(
            fs::read_to_string(tmp.path().join("chat.csv"))
                .unwrap()
                .contains("\"Hello, \"\"world\"\"\"")
        );

        let html_res = export_messages(
            "Alice",
            "iPhone 16 Pro",
            1_700_000_100,
            "abcdef0123456789",
            &items,
            IphoneMessageExportFormat::Html,
            &tmp.path().join("chat.html"),
            true,
        )
        .unwrap();
        assert_eq!(html_res.record_count, 2);
        assert!(
            fs::read_to_string(tmp.path().join("chat.html"))
                .unwrap()
                .contains("not a forensic certification")
        );

        // Wrapped transcript must NEVER truncate messages at 120 chars.
        let lines = build_wrapped_transcript(
            "Alice",
            "iPhone 16 Pro",
            1_700_000_100,
            "abcdef0123456789",
            &items,
            true,
        );
        let unwrapped = lines
            .iter()
            .map(|l| l.strip_prefix("  ").unwrap_or(l))
            .collect::<Vec<_>>()
            .join("");
        assert!(unwrapped.contains("你好世界"));
        assert!(unwrapped.contains(long_tail));

        // Pure-Rust ASCII wrapped fallback preserves full wrapped content with zero truncation.
        let ascii_lines = wrap_unicode_lines(&format!("{} {long_tail}", "A".repeat(200)), 80);
        let (ascii_pdf, ascii_pages) = render_ascii_wrapped_pdf(&ascii_lines);
        assert!(ascii_pdf.starts_with(b"%PDF-1.4"));
        assert_eq!(ascii_pages, 1);
        let pdf_unwrapped = String::from_utf8_lossy(&ascii_pdf).replace(") Tj T*\n(", "");
        assert!(pdf_unwrapped.contains(long_tail));

        // On macOS, native CoreText + CoreGraphics PDF must preserve CJK, Emoji, RTL Arabic,
        // combining marks, AND subsequent lines without `cupsfilter`'s astral-plane truncation!
        #[cfg(target_os = "macos")]
        {
            let unicode_items = vec![
                IphoneMessageItem {
                    id: "u1".into(),
                    from_me: false,
                    sender: "Alice".into(),
                    text: "START 中文 🌍 مرحبا e\u{0301}".into(),
                    sent_at: 1_700_000_000,
                    is_read: true,
                    attachment_name: None,
                    attachment_size: None,
                },
                IphoneMessageItem {
                    id: "u2".into(),
                    from_me: true,
                    sender: "Me".into(),
                    text: format!("SENTINEL next row {long_tail}"),
                    sent_at: 1_700_000_060,
                    is_read: true,
                    attachment_name: None,
                    attachment_size: None,
                },
            ];
            let pdf_path = tmp.path().join("chat-unicode.pdf");
            let pdf_res = export_messages(
                "Alice · 中文对话",
                "iPhone 16 Pro",
                1_700_000_100,
                "abcdef0123456789",
                &unicode_items,
                IphoneMessageExportFormat::Pdf,
                &pdf_path,
                true,
            )
            .unwrap();
            assert!(pdf_res.page_count >= 1);
            let pdf_bytes = fs::read(&pdf_path).unwrap();
            assert!(pdf_bytes.starts_with(b"%PDF-"));

            // Verify actual extracted PDF text via `pdftotext` when installed on this machine!
            let pdftotext_bin = ["/opt/homebrew/bin/pdftotext", "/usr/local/bin/pdftotext"]
                .into_iter()
                .map(Path::new)
                .find(|p| p.is_file());
            if let Some(bin) = pdftotext_bin {
                let out = std::process::Command::new(bin)
                    .arg(&pdf_path)
                    .arg("-")
                    .output()
                    .unwrap();
                assert!(out.status.success(), "pdftotext failed");
                let extracted = String::from_utf8_lossy(&out.stdout);
                assert!(
                    extracted.contains("START"),
                    "missing START in PDF text: {extracted}"
                );
                assert!(
                    extracted.contains("中文"),
                    "missing CJK in PDF text: {extracted}"
                );
                assert!(
                    extracted.contains("🌍"),
                    "missing emoji in PDF text: {extracted}"
                );
                assert!(
                    extracted.contains("SENTINEL next row"),
                    "missing post-emoji next row in PDF text: {extracted}"
                );
                assert!(
                    extracted.contains(long_tail),
                    "missing long tail in PDF text: {extracted}"
                );
                // Verify Arabic & combining acute / NFC é survived rendering as well.
                assert!(
                    extracted.contains("مرحبا") || extracted.contains("ﺎﺒﺣﺮﻣ"),
                    "missing Arabic text in PDF text: {extracted}"
                );
                assert!(
                    extracted.contains("e\u{0301}") || extracted.contains('é'),
                    "missing combining accent é in PDF text: {extracted}"
                );
            }
        }
    }

    #[test]
    fn nullable_sms_and_whatsapp_columns_are_preserved_without_dropping_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let sms_path = tmp.path().join("sms.db");
        let conn = Connection::open(&sms_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, display_name TEXT, chat_identifier TEXT);
             CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
             CREATE TABLE message (ROWID INTEGER PRIMARY KEY, is_from_me INTEGER, handle_id INTEGER, text TEXT, date INTEGER, is_read INTEGER);
             CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
             INSERT INTO chat(ROWID, display_name, chat_identifier) VALUES (1, NULL, NULL);
             INSERT INTO message(ROWID, is_from_me, handle_id, text, date, is_read) VALUES (10, NULL, NULL, 'nullable fields', NULL, NULL);
             INSERT INTO chat_message_join(chat_id, message_id) VALUES (1, 10);",
        )
        .unwrap();
        let (total, threads) = parse_sms_threads_conn(&conn).unwrap();
        assert_eq!(total, 1);
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].title, "Unknown");
        let items = parse_sms_thread_items_conn(&conn, "sms:1").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "nullable fields");

        let wa_path = tmp.path().join("wa.sqlite");
        let wconn = Connection::open(&wa_path).unwrap();
        wconn
            .execute_batch(
                "CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZPARTNERNAME TEXT, ZCONTACTJID TEXT, ZMESSAGECOUNTER INTEGER, ZLASTMESSAGEDATE REAL);
                 CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZISFROMME INTEGER, ZFROMJID TEXT, ZTEXT TEXT, ZMESSAGEDATE REAL);
                 INSERT INTO ZWACHATSESSION(Z_PK, ZPARTNERNAME, ZCONTACTJID, ZMESSAGECOUNTER, ZLASTMESSAGEDATE) VALUES (1, NULL, NULL, NULL, NULL);
                 INSERT INTO ZWAMESSAGE(Z_PK, ZCHATSESSION, ZISFROMME, ZFROMJID, ZTEXT, ZMESSAGEDATE) VALUES (2, 1, NULL, NULL, 'wa nullable', NULL);",
            )
            .unwrap();
        let (wtotal, wthreads) = parse_whatsapp_threads_conn(&wconn).unwrap();
        assert_eq!(wtotal, 1);
        assert_eq!(wthreads.len(), 1);
        assert_eq!(wthreads[0].title, "Unknown");
        let witems = parse_whatsapp_thread_items_conn(&wconn, "wa:1").unwrap();
        assert_eq!(witems.len(), 1);
        assert_eq!(witems[0].text, "wa nullable");
    }

    #[test]
    fn csv_escape_neutralizes_formula_injection_prefixes() {
        assert_eq!(csv_escape("=SUM(A1:A2)"), "'=SUM(A1:A2)");
        assert_eq!(csv_escape("+cmd|' /C calc'!A0"), "'+cmd|' /C calc'!A0");
        assert_eq!(csv_escape("-2+3"), "'-2+3");
        assert_eq!(csv_escape("@SUM(1+1)"), "'@SUM(1+1)");
        assert_eq!(csv_escape("  =1+1,2"), "\"'  =1+1,2\"");
        assert_eq!(csv_escape("Normal message"), "Normal message");
    }

    #[test]
    fn notes_are_loaded_from_library_notes_notestore_path() {
        let tmp = tempfile::tempdir().unwrap();
        let backup_dir = tmp.path().join("00008140-NOTES");
        fs::create_dir_all(backup_dir.join("11")).unwrap();

        let mut manifest = plist::Dictionary::new();
        manifest.insert("IsEncrypted".into(), plist::Value::Boolean(false));
        plist::to_file_xml(
            backup_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest),
        )
        .unwrap();

        let file_id = "11223344556677889900aabbccddeeff11223344";
        let note_db = backup_dir.join("11").join(file_id);
        let nconn = Connection::open(&note_db).unwrap();
        nconn
            .execute_batch(
                "CREATE TABLE ZICCLOUDSYNCINGOBJECT (Z_PK INTEGER PRIMARY KEY, ZTITLE1 TEXT, ZSNIPPET TEXT, ZMODIFICATIONDATE1 REAL);
                 INSERT INTO ZICCLOUDSYNCINGOBJECT(Z_PK, ZTITLE1, ZSNIPPET, ZMODIFICATIONDATE1) VALUES (1, 'Packing List', 'USB 3 cable', 780000000);",
            )
            .unwrap();
        drop(nconn);

        let mconn = Connection::open(backup_dir.join("Manifest.db")).unwrap();
        mconn
            .execute_batch(
                "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
            )
            .unwrap();
        mconn
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'AppDomainGroup-group.com.apple.notes', 'Library/Notes/NoteStore.sqlite', 1, NULL)",
                [file_id],
            )
            .unwrap();
        drop(mconn);

        let opened = OpenedBackup::open(&backup_dir, None).unwrap();
        let ov = load_messages_overview(&opened, "snap-notes", 1_700_000_000).unwrap();
        assert_eq!(ov.counts.get("notes").copied(), Some(1));
        assert_eq!(ov.notes.len(), 1);
        assert_eq!(ov.notes[0].title, "Packing List");
    }

    #[test]
    fn call_history_blob_address_and_whatsapp_snippet_are_parsed() {
        let tmp = tempfile::tempdir().unwrap();
        let call_conn = Connection::open(tmp.path().join("CallHistory.storedata")).unwrap();
        call_conn
            .execute_batch(
                "CREATE TABLE ZCALLRECORD (Z_PK INTEGER PRIMARY KEY, ZADDRESS BLOB, ZDATE REAL, ZDURATION REAL, ZORIGINATED INTEGER, ZANSWERED INTEGER);
                 INSERT INTO ZCALLRECORD(Z_PK, ZADDRESS, ZDATE, ZDURATION, ZORIGINATED, ZANSWERED) VALUES (1, CAST('+8613800138000' AS BLOB), 780000000, 42.5, 1, 1);
                 INSERT INTO ZCALLRECORD(Z_PK, ZADDRESS, ZDATE, ZDURATION, ZORIGINATED, ZANSWERED) VALUES (2, 'alice@example.com', 780000100, 0.0, 0, 0);",
            )
            .unwrap();
        let calls = parse_call_history_conn(&call_conn).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].address, "alice@example.com");
        assert_eq!(calls[0].direction, IphoneCallDirection::Missed);
        assert_eq!(calls[1].address, "+8613800138000");
        assert_eq!(calls[1].direction, IphoneCallDirection::Outgoing);

        // WhatsApp without ZLASTMESSAGETEXT column falls back to latest ZWAMESSAGE.ZTEXT.
        let wa1 = Connection::open(tmp.path().join("wa1.sqlite")).unwrap();
        wa1.execute_batch(
            "CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZPARTNERNAME TEXT, ZCONTACTJID TEXT, ZMESSAGECOUNTER INTEGER, ZLASTMESSAGEDATE REAL);
             CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZISFROMME INTEGER, ZFROMJID TEXT, ZTEXT TEXT, ZMESSAGEDATE REAL);
             INSERT INTO ZWACHATSESSION VALUES (1, 'Bob', 'bob@s.whatsapp.net', 2, 780000200);
             INSERT INTO ZWAMESSAGE VALUES (10, 1, 0, 'bob', 'Earlier message', 780000100);
             INSERT INTO ZWAMESSAGE VALUES (11, 1, 1, 'me', 'Latest WhatsApp snippet', 780000200);",
        )
        .unwrap();
        let (_, t1) = parse_whatsapp_threads_conn(&wa1).unwrap();
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].snippet, "Latest WhatsApp snippet");

        // WhatsApp with ZLASTMESSAGETEXT column uses it directly.
        let wa2 = Connection::open(tmp.path().join("wa2.sqlite")).unwrap();
        wa2.execute_batch(
            "CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, ZPARTNERNAME TEXT, ZCONTACTJID TEXT, ZMESSAGECOUNTER INTEGER, ZLASTMESSAGEDATE REAL, ZLASTMESSAGETEXT TEXT);
             CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, ZCHATSESSION INTEGER, ZISFROMME INTEGER, ZFROMJID TEXT, ZTEXT TEXT, ZMESSAGEDATE REAL);
             INSERT INTO ZWACHATSESSION VALUES (1, 'Carol', 'carol@s.whatsapp.net', 1, 780000300, 'Direct last message text');",
        )
        .unwrap();
        let (_, t2) = parse_whatsapp_threads_conn(&wa2).unwrap();
        assert_eq!(t2.len(), 1);
        assert_eq!(t2[0].snippet, "Direct last message text");
    }

    #[cfg(unix)]
    #[test]
    fn export_messages_rejects_bad_extension_overwrite_and_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let items = vec![IphoneMessageItem {
            id: "1".into(),
            from_me: false,
            sender: "Alice".into(),
            text: "hello".into(),
            sent_at: 1_700_000_000,
            is_read: true,
            attachment_name: None,
            attachment_size: None,
        }];

        // Extension mismatch must fail before touching disk.
        let bad_ext = tmp.path().join("chat.txt");
        let err = export_messages(
            "Alice",
            "iPhone",
            1_700_000_000,
            "deadbeef",
            &items,
            IphoneMessageExportFormat::Csv,
            &bad_ext,
            true,
        )
        .unwrap_err();
        assert_eq!(err.code, "E_INVALID_ARG");
        assert!(!bad_ext.exists());

        // Existing target file must NOT be silently overwritten (`E_CONFLICT`).
        let existing = tmp.path().join("existing.csv");
        fs::write(&existing, b"keep-me").unwrap();
        let conflict = export_messages(
            "Alice",
            "iPhone",
            1_700_000_000,
            "deadbeef",
            &items,
            IphoneMessageExportFormat::Csv,
            &existing,
            true,
        )
        .unwrap_err();
        assert_eq!(conflict.code, "E_CONFLICT");
        assert_eq!(fs::read(&existing).unwrap(), b"keep-me");

        // Symlink target file must be blocked.
        let victim = tmp.path().join("victim.txt");
        fs::write(&victim, b"untouched").unwrap();
        let link_file = tmp.path().join("evil.html");
        symlink(&victim, &link_file).unwrap();
        let sym_err = export_messages(
            "Alice",
            "iPhone",
            1_700_000_000,
            "deadbeef",
            &items,
            IphoneMessageExportFormat::Html,
            &link_file,
            true,
        )
        .unwrap_err();
        assert_eq!(sym_err.code, "E_INVALID_ARG");
        assert_eq!(sym_err.message, "export_symlink_blocked");
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");

        // Symlink parent directory must be blocked.
        let escape_dir = tmp.path().join("escape-dir");
        fs::create_dir_all(&escape_dir).unwrap();
        let link_dir = tmp.path().join("sym-dir");
        symlink(&escape_dir, &link_dir).unwrap();
        let parent_err = export_messages(
            "Alice",
            "iPhone",
            1_700_000_000,
            "deadbeef",
            &items,
            IphoneMessageExportFormat::Html,
            &link_dir.join("out.html"),
            true,
        )
        .unwrap_err();
        assert_eq!(parent_err.code, "E_INVALID_ARG");
        assert_eq!(parent_err.message, "export_symlink_blocked");
        assert!(!escape_dir.join("out.html").exists());
    }
}
