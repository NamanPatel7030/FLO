//! Local storage: SQLCipher-encrypted SQLite. Key lives in the OS keychain.
use crate::model::*;
// the model's Connection (a user's MCP server / platform), not rusqlite's
use crate::model::Connection as UserConnection;
use anyhow::Result;
use chrono::{DateTime, Duration, Local, NaiveDate, Timelike};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::HashMap;
use std::path::Path;

pub struct Db {
    conn: Mutex<Connection>,
}

const PROJECT_COLORS: &[&str] = &["#8b5cf6", "#06b6d4", "#f59e0b", "#10b981", "#ec4899", "#3b82f6", "#ef4444"];

/// Millisecond precision: every JS engine (incl. WebKit) parses this reliably.
pub(crate) fn now() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// An exchange more than this long after the previous one starts a new Assistant thread.
pub const THREAD_GAP_MINUTES: i64 = 30;

/// `next` is at most `THREAD_GAP_MINUTES` after `prev` (unparseable times never join).
pub fn within_thread_gap(prev: &str, next: &str) -> bool {
    match (DateTime::parse_from_rfc3339(prev), DateTime::parse_from_rfc3339(next)) {
        (Ok(p), Ok(n)) => n.signed_duration_since(p) <= Duration::minutes(THREAD_GAP_MINUTES),
        _ => false,
    }
}

/// Pure (unit-tested): thread ids for rows that have none, by the time-gap rule. `rows` are
/// (id, created_at, thread_id) oldest first; returns (id, thread_id) for the rows that lacked one.
/// A row joins the previous row's thread when it came within the gap, else starts its own.
pub fn assign_threads(rows: &[(String, String, Option<String>)]) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut prev: Option<(&str, String)> = None; // (created_at, thread)
    for (id, at, t) in rows {
        let thread = match (t, &prev) {
            (Some(t), _) => t.clone(),
            (None, Some((pat, pt))) if within_thread_gap(pat, at) => pt.clone(),
            (None, _) => id.clone(),
        };
        if t.is_none() {
            out.push((id.clone(), thread.clone()));
        }
        prev = Some((at.as_str(), thread));
    }
    out
}

/// Give every assistant_log row without a thread one (old rows, rows synced from an older peer).
fn backfill_threads(c: &Connection) -> Result<()> {
    let missing: i64 = c.query_row("SELECT COUNT(*) FROM assistant_log WHERE thread_id IS NULL", [], |r| r.get(0))?;
    if missing == 0 {
        return Ok(());
    }
    let rows = {
        let mut st = c.prepare("SELECT id, created_at, thread_id FROM assistant_log ORDER BY created_at, id")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let tx = c.unchecked_transaction()?;
    for (id, t) in assign_threads(&rows) {
        tx.execute("UPDATE assistant_log SET thread_id = ?2 WHERE id = ?1", params![id, t])?;
    }
    tx.commit()?;
    Ok(())
}

impl Db {
    /// Open (or create) the encrypted database. `key_hex` = 64 hex chars.
    pub fn open(path: &Path, key_hex: Option<&str>) -> Result<Self> {
        let conn = Connection::open(path)?;
        if let Some(k) = key_hex {
            conn.execute_batch(&format!("PRAGMA key = \"x'{k}'\";"))?;
        }
        Self::init(conn)
    }

    /// Direct access for generic, table-level work (encrypted sync, see sync.rs).
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        f(&self.conn.lock())
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            -- deleted rows (a removed note, a forgotten word) are overwritten with zeros, not just unlinked
            PRAGMA secure_delete = ON;
            CREATE TABLE IF NOT EXISTS dictations(
              id TEXT PRIMARY KEY, created_at TEXT NOT NULL, app TEXT NOT NULL, mode TEXT NOT NULL,
              raw_text TEXT NOT NULL, final_text TEXT NOT NULL, words INTEGER NOT NULL,
              duration_ms INTEGER NOT NULL, latency_ms INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS projects(
              id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT, status TEXT NOT NULL,
              color TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS todos(
              id TEXT PRIMARY KEY, title TEXT NOT NULL, reason TEXT, person TEXT, app TEXT,
              source TEXT NOT NULL, status TEXT NOT NULL, project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
              due TEXT, confidence REAL, created_at TEXT NOT NULL, completed_at TEXT);
            CREATE TABLE IF NOT EXISTS notes(
              id TEXT PRIMARY KEY, title TEXT NOT NULL, kind TEXT NOT NULL,
              project_id TEXT REFERENCES projects(id) ON DELETE SET NULL,
              transcript TEXT NOT NULL, summary TEXT NOT NULL, action_items TEXT NOT NULL,
              duration_sec REAL NOT NULL, created_at TEXT NOT NULL, live INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS dictionary(id TEXT PRIMARY KEY, word TEXT NOT NULL, replacement TEXT);
            CREATE TABLE IF NOT EXISTS claude_events(
              id TEXT PRIMARY KEY, kind TEXT NOT NULL, session_id TEXT NOT NULL, project TEXT NOT NULL,
              cwd TEXT NOT NULL, message TEXT NOT NULL, at TEXT NOT NULL, seen INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS claude_sessions(
              session_id TEXT PRIMARY KEY, project TEXT NOT NULL, cwd TEXT NOT NULL, status TEXT NOT NULL,
              message TEXT NOT NULL, updated_at TEXT NOT NULL, app_bundle TEXT, terminal TEXT,
              dismissed INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS vault_notes(
              id TEXT PRIMARY KEY, title TEXT NOT NULL, kind TEXT NOT NULL, content TEXT NOT NULL DEFAULT '',
              created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS vault_links(
              source TEXT NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'wiki',
              PRIMARY KEY(source, target, kind));
            CREATE TABLE IF NOT EXISTS skills(
              id TEXT PRIMARY KEY, name TEXT NOT NULL, triggers TEXT NOT NULL DEFAULT '', instructions TEXT NOT NULL DEFAULT '',
              platforms TEXT NOT NULL DEFAULT '[]', mode TEXT NOT NULL DEFAULT 'write', enabled INTEGER NOT NULL DEFAULT 1,
              uses INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS connections(
              id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, transport TEXT NOT NULL DEFAULT 'stdio',
              command TEXT NOT NULL DEFAULT '', args TEXT NOT NULL DEFAULT '[]', url TEXT NOT NULL DEFAULT '',
              env TEXT NOT NULL DEFAULT '{}', description TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1,
              created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS context_docs(
              id TEXT PRIMARY KEY, title TEXT NOT NULL, content TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
              pinned INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS attention_snapshots(
              window_key TEXT PRIMARY KEY, app TEXT NOT NULL, text TEXT NOT NULL, at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS assistant_log(id TEXT PRIMARY KEY, created_at TEXT NOT NULL, json TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS meeting_meta(note_id TEXT PRIMARY KEY, json TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS voices(
              name TEXT PRIMARY KEY, embedding BLOB NOT NULL, samples INTEGER NOT NULL, updated_at TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS idx_dict_created ON dictations(created_at);
            CREATE INDEX IF NOT EXISTS idx_todos_status ON todos(status);
            "#,
        )?;
        // additive migrations (ignore "duplicate column")
        for sql in [
            "ALTER TABLE claude_events ADD COLUMN app_bundle TEXT",
            "ALTER TABLE claude_events ADD COLUMN terminal TEXT",
            "ALTER TABLE claude_sessions ADD COLUMN transcript TEXT",
            "ALTER TABLE todos ADD COLUMN remind_at TEXT",
            "ALTER TABLE todos ADD COLUMN reminded INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE projects ADD COLUMN client TEXT",
            "ALTER TABLE projects ADD COLUMN client_details TEXT",
            "ALTER TABLE projects ADD COLUMN keywords TEXT",
            "ALTER TABLE projects ADD COLUMN repo_url TEXT",
            "ALTER TABLE projects ADD COLUMN local_path TEXT",
            "CREATE TABLE IF NOT EXISTS code_runs(
              id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
              prompt TEXT NOT NULL, agent TEXT NOT NULL, mode TEXT NOT NULL, status TEXT NOT NULL,
              created_at TEXT NOT NULL, finished_at TEXT, exit_code INTEGER)",
            "ALTER TABLE skills ADD COLUMN graph TEXT NOT NULL DEFAULT ''",
            "ALTER TABLE skills ADD COLUMN connections TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE skills ADD COLUMN schedule TEXT",
            "ALTER TABLE skills ADD COLUMN last_run TEXT",
            "ALTER TABLE todos ADD COLUMN note_id TEXT",
            // Assistant threads: rows written before this get one by the time-gap rule (below)
            "ALTER TABLE assistant_log ADD COLUMN thread_id TEXT",
            "CREATE INDEX IF NOT EXISTS idx_assistant_created ON assistant_log(created_at)",
            "CREATE INDEX IF NOT EXISTS idx_assistant_thread ON assistant_log(thread_id, created_at)",
            // Connect with Google: the calendar cache (local only, never synced; cleared on disconnect)
            "CREATE TABLE IF NOT EXISTS google_cache(key TEXT PRIMARY KEY, json TEXT NOT NULL, updated_at TEXT NOT NULL)",
            // Task capture: titles of auto-added to-dos the user deleted, so Attention doesn't re-add them
            "CREATE TABLE IF NOT EXISTS dismissed_todos(title TEXT PRIMARY KEY, at TEXT NOT NULL)",
        ] {
            let _ = conn.execute(sql, []);
        }
        // Learning (learning.rs): screen words, the user's fixes, per-app style. Local only, never synced.
        for sql in crate::learning::SCHEMA {
            conn.execute(sql, [])?;
        }
        backfill_threads(&conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    // ── dictations ──────────────────────────────────────────────────────────
    pub fn insert_dictation(&self, d: &Dictation) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO dictations VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![d.id, d.created_at, d.app, d.mode.as_str(), d.raw_text, d.final_text, d.words, d.duration_ms, d.latency_ms],
        )?;
        Ok(())
    }

    pub fn list_dictations(&self, limit: u32) -> Result<Vec<Dictation>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM dictations ORDER BY created_at DESC LIMIT ?1")?;
        let rows = st.query_map([limit], row_dictation)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn dictations_since(&self, since: &str) -> Result<Vec<Dictation>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM dictations WHERE created_at >= ?1")?;
        let rows = st.query_map([since], row_dictation)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ── projects ────────────────────────────────────────────────────────────
    pub fn create_project(&self, name: &str, description: Option<&str>) -> Result<Project> {
        let id = new_id();
        let count: i64 = self.conn.lock().query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
        let color = PROJECT_COLORS[(count as usize) % PROJECT_COLORS.len()];
        // explicit columns: positional inserts break as soon as a column is added
        self.conn.lock().execute(
            "INSERT INTO projects (id,name,description,status,color,updated_at) VALUES (?1,?2,?3,'active',?4,?5)",
            params![id, name.trim(), description, color, now()],
        )?;
        Ok(self.get_project(&id)?.expect("just inserted"))
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.list_projects()?.into_iter().find(|p| p.id == id))
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let c = self.conn.lock();
        let mut st = c.prepare(
            "SELECT p.id,p.name,p.description,p.status,p.color,p.updated_at,
               (SELECT COUNT(*) FROM todos t WHERE t.project_id=p.id AND t.status IN ('open','snoozed')),
               (SELECT COUNT(*) FROM todos t WHERE t.project_id=p.id AND t.status='done'),
               (SELECT n.title FROM notes n WHERE n.project_id=p.id ORDER BY n.created_at DESC LIMIT 1),
               p.client, p.client_details, p.keywords, p.repo_url, p.local_path
             FROM projects p ORDER BY p.updated_at DESC",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(Project {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    status: r.get(3)?,
                    color: r.get(4)?,
                    updated_at: r.get(5)?,
                    open_todos: r.get(6)?,
                    done_todos: r.get(7)?,
                    last_note: r.get(8)?,
                    client: r.get(9)?,
                    client_details: r.get(10)?,
                    keywords: r.get(11)?,
                    repo_url: r.get(12)?,
                    local_path: r.get(13)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Set client name / details / keywords (Some("") clears a field).
    pub fn update_project_client(&self, id: &str, client: Option<&str>, details: Option<&str>, keywords: Option<&str>) -> Result<()> {
        let c = self.conn.lock();
        let norm = |v: &str| (!v.trim().is_empty()).then(|| v.trim().to_string());
        if let Some(v) = client {
            c.execute("UPDATE projects SET client=?2 WHERE id=?1", params![id, norm(v)])?;
        }
        if let Some(v) = details {
            c.execute("UPDATE projects SET client_details=?2 WHERE id=?1", params![id, norm(v)])?;
        }
        if let Some(v) = keywords {
            c.execute("UPDATE projects SET keywords=?2 WHERE id=?1", params![id, norm(v)])?;
        }
        c.execute("UPDATE projects SET updated_at=?2 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    /// The project a captured item belongs to, from its words (name, client, keywords).
    pub fn project_for(&self, text: &str) -> Option<String> {
        let projects = self.list_projects().ok()?;
        let cands: Vec<(String, Vec<(String, u32)>)> = projects
            .iter()
            .filter(|p| p.status != "done")
            .map(|p| {
                let mut terms = vec![(p.name.clone(), 2)];
                if let Some(c) = &p.client {
                    terms.push((c.clone(), 2));
                }
                for k in p.keywords.as_deref().unwrap_or("").split(',') {
                    terms.push((k.trim().to_string(), 1));
                }
                (p.id.clone(), terms)
            })
            .collect();
        crate::text::match_project(text, &cands)
    }

    pub fn update_project(&self, id: &str, name: Option<&str>, description: Option<&str>, status: Option<&str>) -> Result<()> {
        let c = self.conn.lock();
        if let Some(n) = name {
            c.execute("UPDATE projects SET name=?2 WHERE id=?1", params![id, n])?;
        }
        if let Some(d) = description {
            c.execute("UPDATE projects SET description=?2 WHERE id=?1", params![id, d])?;
        }
        if let Some(s) = status {
            c.execute("UPDATE projects SET status=?2 WHERE id=?1", params![id, s])?;
        }
        c.execute("UPDATE projects SET updated_at=?2 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    pub fn touch_project(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("UPDATE projects SET updated_at=?2 WHERE id=?1", params![id, now()])?;
        Ok(())
    }

    pub fn delete_project(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM projects WHERE id=?1", [id])?;
        Ok(())
    }

    // ── project code (see code.rs) ──────────────────────────────────────────
    /// Link (or with None, None unlink) a repo / folder to a project.
    pub fn set_project_code(&self, id: &str, repo_url: Option<&str>, local_path: Option<&str>) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE projects SET repo_url=?2, local_path=?3, updated_at=?4 WHERE id=?1",
            params![id, repo_url, local_path, now()],
        )?;
        Ok(())
    }

    pub fn insert_code_run(&self, r: &crate::code::CodeRun) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO code_runs (id,project_id,prompt,agent,mode,status,created_at,finished_at,exit_code) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![r.id, r.project_id, r.prompt, r.agent, r.mode, r.status, r.created_at, r.finished_at, r.exit_code],
        )?;
        Ok(())
    }

    pub fn finish_code_run(&self, id: &str, status: &str, exit_code: Option<i32>) -> Result<()> {
        self.conn.lock().execute("UPDATE code_runs SET status=?2, exit_code=?3, finished_at=?4 WHERE id=?1", params![id, status, exit_code, now()])?;
        Ok(())
    }

    pub fn list_code_runs(&self, project_id: &str, limit: u32) -> Result<Vec<crate::code::CodeRun>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id,project_id,prompt,agent,mode,status,created_at,finished_at,exit_code FROM code_runs WHERE project_id=?1 ORDER BY created_at DESC LIMIT ?2")?;
        let rows = st
            .query_map(params![project_id, limit], |r| {
                Ok(crate::code::CodeRun {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    prompt: r.get(2)?,
                    agent: r.get(3)?,
                    mode: r.get(4)?,
                    status: r.get(5)?,
                    created_at: r.get(6)?,
                    finished_at: r.get(7)?,
                    exit_code: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ── skills ──────────────────────────────────────────────────────────────
    pub fn list_skills(&self) -> Result<Vec<Skill>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id,name,triggers,instructions,platforms,mode,enabled,uses,created_at,graph,connections,schedule,last_run FROM skills ORDER BY uses DESC, created_at DESC")?;
        let rows = st
            .query_map([], |r| {
                Ok(Skill {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    triggers: r.get(2)?,
                    instructions: r.get(3)?,
                    platforms: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    mode: r.get(5)?,
                    enabled: r.get::<_, i64>(6)? != 0,
                    uses: r.get(7)?,
                    created_at: r.get(8)?,
                    graph: r.get(9)?,
                    connections: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
                    schedule: r.get(11)?,
                    last_run: r.get(12)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Create (empty id) or update a skill; returns it as stored.
    pub fn save_skill(&self, s: &Skill) -> Result<Skill> {
        let mut s = s.clone();
        if s.id.is_empty() {
            s.id = new_id();
            s.created_at = now();
        }
        if s.mode != "do" {
            s.mode = "write".into();
        }
        // a schedule must be a valid 5-field cron; blank = no schedule
        s.schedule = s.schedule.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(String::from);
        if let Some(c) = &s.schedule {
            crate::cron::Cron::parse(c).map_err(|e| anyhow::anyhow!("Schedule: {e}"))?;
        }
        self.conn.lock().execute(
            "INSERT INTO skills (id,name,triggers,instructions,platforms,mode,enabled,uses,created_at,graph,connections,schedule) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(id) DO UPDATE SET name=?2, triggers=?3, instructions=?4, platforms=?5, mode=?6, enabled=?7, graph=?10, connections=?11, schedule=?12",
            params![
                s.id,
                s.name.trim(),
                s.triggers.trim(),
                s.instructions.trim(),
                serde_json::to_string(&s.platforms)?,
                s.mode,
                s.enabled as i64,
                s.uses,
                s.created_at,
                s.graph,
                serde_json::to_string(&s.connections)?,
                s.schedule
            ],
        )?;
        Ok(self.list_skills()?.into_iter().find(|x| x.id == s.id).unwrap_or(s))
    }

    // ── connections (custom platforms + MCP servers) ────────────────────────
    pub fn list_connections(&self) -> Result<Vec<UserConnection>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id,name,kind,transport,command,args,url,env,description,enabled,created_at FROM connections ORDER BY created_at")?;
        let rows = st
            .query_map([], |r| {
                Ok(UserConnection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    transport: r.get(3)?,
                    command: r.get(4)?,
                    args: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
                    url: r.get(6)?,
                    env: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
                    description: r.get(8)?,
                    enabled: r.get::<_, i64>(9)? != 0,
                    created_at: r.get(10)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn save_connection(&self, c: &UserConnection) -> Result<UserConnection> {
        let mut c = c.clone();
        if c.id.is_empty() {
            c.id = new_id();
            c.created_at = now();
        }
        if c.kind != "mcp" {
            c.kind = "platform".into();
        }
        if c.transport != "http" {
            c.transport = "stdio".into();
        }
        self.conn.lock().execute(
            "INSERT INTO connections (id,name,kind,transport,command,args,url,env,description,enabled,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET name=?2, kind=?3, transport=?4, command=?5, args=?6, url=?7, env=?8, description=?9, enabled=?10",
            params![
                c.id,
                c.name.trim(),
                c.kind,
                c.transport,
                c.command.trim(),
                serde_json::to_string(&c.args)?,
                c.url.trim(),
                serde_json::to_string(&c.env)?,
                c.description.trim(),
                c.enabled as i64,
                c.created_at
            ],
        )?;
        Ok(self.list_connections()?.into_iter().find(|x| x.id == c.id).unwrap_or(c))
    }

    pub fn delete_connection(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM connections WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn delete_skill(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM skills WHERE id=?1", params![id])?;
        Ok(())
    }

    /// Record when a scheduled skill last ran (the scheduler runs each slot once).
    pub fn set_skill_last_run(&self, id: &str, at: &str) -> Result<()> {
        self.conn.lock().execute("UPDATE skills SET last_run=?2 WHERE id=?1", params![id, at])?;
        Ok(())
    }

    pub fn bump_skill_use(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("UPDATE skills SET uses=uses+1 WHERE id=?1", params![id])?;
        Ok(())
    }

    /// Find a project by fuzzy name.
    pub fn find_project(&self, name: &str) -> Result<Option<Project>> {
        let projects = self.list_projects()?;
        let cands: Vec<(String, String)> = projects.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
        Ok(crate::text::best_match(name, &cands).and_then(|(id, _)| projects.iter().find(|p| &p.id == id).cloned()))
    }

    // ── todos ───────────────────────────────────────────────────────────────
    pub fn insert_todo(&self, t: &Todo) -> Result<()> {
        // a deadline in the words ("by next Monday") becomes the due date + a 5-min-early reminder
        let mut owned;
        let t = if t.due.is_none() || t.project_id.is_none() || t.remind_at.is_none() {
            owned = t.clone();
            if owned.due.is_none() {
                owned.due = Self::due_from_words(&t.title, &t.created_at);
            }
            // every dated to-do gets a reminder (date-only ones at 9:55 that day) unless it's already past
            if owned.remind_at.is_none() {
                owned.remind_at = Self::remind_at_for(owned.due.as_deref()).filter(|r| !Self::is_past(r));
            }
            // file it under the project its words point to (name, client, keywords)
            if owned.project_id.is_none() {
                let words = [Some(t.title.as_str()), t.reason.as_deref(), t.person.as_deref(), t.app.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
                owned.project_id = self.project_for(&words);
            }
            &owned
        } else {
            t
        };
        self.conn.lock().execute(
            "INSERT INTO todos (id,title,reason,person,app,source,status,project_id,due,confidence,created_at,completed_at,note_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![t.id, t.title, t.reason, t.person, t.app, t.source, t.status, t.project_id, t.due, t.confidence, t.created_at, t.completed_at, t.note_id],
        )?;
        if let Some(r) = &t.remind_at {
            self.conn.lock().execute("UPDATE todos SET remind_at=?2, reminded=0 WHERE id=?1", params![t.id, r])?;
        }
        if let Some(p) = &t.project_id {
            self.touch_project(p)?;
        }
        Ok(())
    }

/// Due date (RFC3339) named in a to-do's words, relative to when it was written.
    pub fn due_from_words(title: &str, created_at: &str) -> Option<String> {
        let base = chrono::DateTime::parse_from_rfc3339(created_at).map(|d| d.with_timezone(&Local)).unwrap_or_else(|_| Local::now());
        crate::text::parse_due(title, base).map(|d| d.to_rfc3339())
    }

    /// Open to-dos without a due date whose words name one ("by next Monday") get it, with a
    /// reminder if that's still ahead. Runs at start-up; returns how many were dated.
    pub fn backfill_due_dates(&self) -> Result<usize> {
        let todos = self.list_todos()?;
        let now = Local::now();
        let mut n = 0;
        for t in todos.into_iter().filter(|t| t.status == "open" && t.due.is_none()) {
            let Some(due) = Self::due_from_words(&t.title, &t.created_at) else { continue };
            let remind = Self::remind_at_for(Some(&due)).filter(|r| chrono::DateTime::parse_from_rfc3339(r).map(|r| r > now).unwrap_or(false));
            self.conn.lock().execute("UPDATE todos SET due=?2 WHERE id=?1", params![t.id, due])?;
            if let Some(r) = remind {
                self.conn.lock().execute("UPDATE todos SET remind_at=?2, reminded=0 WHERE id=?1", params![t.id, r])?;
            }
            n += 1;
        }
        Ok(n)
    }

    /// 5 minutes before a due time, in local time (RFC3339). A date-only due ("2026-11-06")
    /// counts as 10:00 local that day (same rule as `text::parse_due`), so it's reminded at 9:55.
    /// None when there's no due date or it doesn't parse.
    pub fn remind_at_for(due: Option<&str>) -> Option<String> {
        let d = due?.trim();
        let t = if d.len() <= 10 {
            let day = NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
            day.and_hms_opt(10, 0, 0)?.and_local_timezone(Local).earliest()?
        } else {
            chrono::DateTime::parse_from_rfc3339(d).ok()?.with_timezone(&Local)
        };
        Some((t - Duration::minutes(5)).to_rfc3339())
    }

    /// An RFC3339 time that has already passed (unparseable counts as not past).
    fn is_past(at: &str) -> bool {
        chrono::DateTime::parse_from_rfc3339(at).map(|t| t < Local::now() - Duration::minutes(1)).unwrap_or(false)
    }

    /// Open to-dos whose reminder time has arrived and haven't been notified yet.
    /// Compared as instants, not text: a reminder stored as `Z` or another offset still fires
    /// at the right moment.
    pub fn due_reminders(&self) -> Result<Vec<Todo>> {
        let now = Local::now();
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM todos WHERE status='open' AND reminded=0 AND remind_at IS NOT NULL")?;
        let rows = st.query_map([], row_todo)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter(|t| t.remind_at.as_deref().and_then(|r| chrono::DateTime::parse_from_rfc3339(r).ok()).is_some_and(|r| r <= now))
            .collect())
    }

    pub fn mark_reminded(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("UPDATE todos SET reminded=1 WHERE id=?1", [id])?;
        Ok(())
    }

    /// Set/replace a reminder time directly (snooze / "remind me in N min").
    pub fn set_remind(&self, id: &str, remind_at: Option<&str>) -> Result<()> {
        self.conn.lock().execute("UPDATE todos SET remind_at=?2, reminded=0 WHERE id=?1", params![id, remind_at])?;
        Ok(())
    }

    pub fn add_todo(&self, title: &str, source: &str, project_id: Option<String>, due: Option<String>) -> Result<Todo> {
        let remind_at = Self::remind_at_for(due.as_deref());
        let t = Todo {
            id: new_id(),
            title: title.trim().to_string(),
            source: source.into(),
            status: "open".into(),
            project_id,
            due,
            remind_at,
            created_at: now(),
            ..Default::default()
        };
        self.insert_todo(&t)?;
        Ok(t)
    }

    pub fn list_todos(&self) -> Result<Vec<Todo>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM todos ORDER BY CASE status WHEN 'open' THEN 0 WHEN 'snoozed' THEN 1 ELSE 2 END, created_at DESC")?;
        let rows = st.query_map([], row_todo)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// To-dos created from one meeting note.
    pub fn todos_for_note(&self, note_id: &str) -> Result<Vec<Todo>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM todos WHERE note_id=?1 ORDER BY created_at")?;
        let rows = st.query_map([note_id], row_todo)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Change a to-do's title and owner together (a speaker was renamed).
    pub fn set_todo_title_person(&self, id: &str, title: &str, person: Option<&str>) -> Result<()> {
        self.conn.lock().execute("UPDATE todos SET title=?2, person=?3 WHERE id=?1", params![id, title, person])?;
        Ok(())
    }

    pub fn open_todo_titles(&self) -> Result<Vec<String>> {
        Ok(self
            .list_todos()?
            .into_iter()
            .filter(|t| t.status != "done" || t.completed_at.as_deref().map(|c| c > &(Local::now() - Duration::days(7)).to_rfc3339()[..]).unwrap_or(false))
            .map(|t| t.title)
            .collect())
    }

    pub fn update_todo(&self, id: &str, status: Option<&str>, title: Option<&str>, project_id: Option<Option<String>>) -> Result<()> {
        let c = self.conn.lock();
        if let Some(s) = status {
            let completed = if s == "done" { Some(now()) } else { None };
            c.execute("UPDATE todos SET status=?2, completed_at=?3 WHERE id=?1", params![id, s, completed])?;
        }
        if let Some(t) = title {
            c.execute("UPDATE todos SET title=?2 WHERE id=?1", params![id, t])?;
        }
        if let Some(p) = project_id {
            c.execute("UPDATE todos SET project_id=?2 WHERE id=?1", params![id, p])?;
        }
        Ok(())
    }

    pub fn delete_todo(&self, id: &str) -> Result<()> {
        let c = self.conn.lock();
        // deleting a to-do Flo added by itself means "not a task": remember it (Task capture)
        let _ = c.execute(
            "INSERT OR REPLACE INTO dismissed_todos(title, at) SELECT title, ?2 FROM todos WHERE id=?1 AND source IN ('attention','meeting')",
            params![id, now()],
        );
        c.execute("DELETE FROM todos WHERE id=?1", [id])?;
        Ok(())
    }

    /// What Attention must not add again: open or snoozed to-dos, ones done in the last 30 days, and
    /// auto-added ones deleted in the last 30 days.
    pub fn capture_seen_titles(&self) -> Result<Vec<String>> {
        let cutoff = (Local::now() - Duration::days(30)).to_rfc3339();
        let mut out: Vec<String> = self
            .list_todos()?
            .into_iter()
            .filter(|t| t.status != "done" || t.completed_at.as_deref().is_some_and(|c| c > cutoff.as_str()))
            .map(|t| t.title)
            .collect();
        let c = self.conn.lock();
        let _ = c.execute("DELETE FROM dismissed_todos WHERE at < ?1", [&cutoff]);
        let mut st = c.prepare("SELECT title FROM dismissed_todos")?;
        out.extend(st.query_map([], |r| r.get::<_, String>(0))?.filter_map(|r| r.ok()));
        Ok(out)
    }

    // ── notes ───────────────────────────────────────────────────────────────
    pub fn upsert_note(&self, n: &Note) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO notes VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(id) DO UPDATE SET title=?2, kind=?3, project_id=?4, transcript=?5, summary=?6,
               action_items=?7, duration_sec=?8, live=?10",
            params![
                n.id, n.title, n.kind, n.project_id,
                serde_json::to_string(&n.transcript)?, n.summary,
                serde_json::to_string(&n.action_items)?, n.duration_sec, n.created_at, n.live as i32
            ],
        )?;
        if let Some(p) = &n.project_id {
            self.touch_project(p)?;
        }
        Ok(())
    }

    pub fn list_notes(&self) -> Result<Vec<Note>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT * FROM notes ORDER BY created_at DESC")?;
        let rows = st.query_map([], row_note)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_note(&self, id: &str) -> Result<Option<Note>> {
        let c = self.conn.lock();
        Ok(c.query_row("SELECT * FROM notes WHERE id=?1", [id], row_note).optional()?)
    }

    pub fn delete_note(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM notes WHERE id=?1", [id])?;
        Ok(())
    }

    /// Mark notes left "live" by a crash as finished.
    pub fn close_stale_live_notes(&self) -> Result<()> {
        self.conn.lock().execute("UPDATE notes SET live=0 WHERE live=1", [])?;
        Ok(())
    }

    // ── meeting speakers (meeting.rs / speakers.rs own the JSON shape) ───────
    // ── Connect with Google cache (google.rs) ───────────────────────────────
    pub fn google_cache_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.lock().query_row("SELECT json FROM google_cache WHERE key=?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn google_cache_set(&self, key: &str, json: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO google_cache VALUES (?1,?2,?3) ON CONFLICT(key) DO UPDATE SET json=?2, updated_at=?3",
            params![key, json, chrono::Local::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn google_cache_clear(&self) -> Result<()> {
        self.conn.lock().execute("DELETE FROM google_cache", [])?;
        Ok(())
    }

    pub fn meeting_meta(&self, note_id: &str) -> Result<Option<String>> {
        Ok(self.conn.lock().query_row("SELECT json FROM meeting_meta WHERE note_id=?1", [note_id], |r| r.get(0)).optional()?)
    }

    pub fn set_meeting_meta(&self, note_id: &str, json: &str) -> Result<()> {
        self.conn.lock().execute("INSERT INTO meeting_meta VALUES (?1,?2) ON CONFLICT(note_id) DO UPDATE SET json=?2", params![note_id, json])?;
        Ok(())
    }

    /// Remembered voices: (name, embedding blob, samples).
    pub fn list_voices(&self) -> Result<Vec<(String, Vec<u8>, u32)>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT name, embedding, samples FROM voices ORDER BY name")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_voice(&self, name: &str, embedding: &[u8], samples: u32) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO voices VALUES (?1,?2,?3,?4) ON CONFLICT(name) DO UPDATE SET embedding=?2, samples=?3, updated_at=?4",
            params![name, embedding, samples, now()],
        )?;
        Ok(())
    }

    /// Forget a remembered voice. Returns whether it existed.
    pub fn delete_voice(&self, name: &str) -> Result<bool> {
        Ok(self.conn.lock().execute("DELETE FROM voices WHERE name=?1", [name])? > 0)
    }

    /// When a remembered voice was last trained: (name, samples, updated_at).
    pub fn voice_summaries(&self) -> Result<Vec<(String, u32, String)>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT name, samples, updated_at FROM voices ORDER BY name")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ── dictionary ──────────────────────────────────────────────────────────
    pub fn list_dictionary(&self) -> Result<Vec<DictionaryEntry>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id, word, replacement FROM dictionary ORDER BY word")?;
        let rows = st
            .query_map([], |r| Ok(DictionaryEntry { id: r.get(0)?, word: r.get(1)?, replacement: r.get(2)? }))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Dictionary, most recently added first (learned corrections matter most when bounded).
    pub fn list_dictionary_recent(&self) -> Result<Vec<DictionaryEntry>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id, word, replacement FROM dictionary ORDER BY rowid DESC")?;
        let rows = st
            .query_map([], |r| Ok(DictionaryEntry { id: r.get(0)?, word: r.get(1)?, replacement: r.get(2)? }))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_dictionary(&self, word: &str, replacement: Option<&str>) -> Result<DictionaryEntry> {
        let e = DictionaryEntry {
            id: new_id(),
            word: word.trim().into(),
            replacement: replacement.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        };
        self.conn.lock().execute("INSERT INTO dictionary VALUES (?1,?2,?3)", params![e.id, e.word, e.replacement])?;
        Ok(e)
    }

    pub fn remove_dictionary(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM dictionary WHERE id=?1", [id])?;
        Ok(())
    }

    // ── claude events ───────────────────────────────────────────────────────
    pub fn insert_claude_event(&self, e: &ClaudeEvent) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO claude_events (id,kind,session_id,project,cwd,message,at,seen,app_bundle,terminal) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![e.id, e.kind, e.session_id, e.project, e.cwd, e.message, e.at, e.seen as i32, e.app_bundle, e.terminal],
        )?;
        Ok(())
    }

    pub fn list_claude_events(&self, limit: u32) -> Result<Vec<ClaudeEvent>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id,kind,session_id,project,cwd,message,at,seen,app_bundle,terminal FROM claude_events ORDER BY at DESC LIMIT ?1")?;
        let rows = st
            .query_map([limit], |r| {
                Ok(ClaudeEvent {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    session_id: r.get(2)?,
                    project: r.get(3)?,
                    cwd: r.get(4)?,
                    message: r.get(5)?,
                    at: r.get(6)?,
                    seen: r.get::<_, i32>(7)? != 0,
                    app_bundle: r.get(8)?,
                    terminal: r.get(9)?,
                    transcript_path: None,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn mark_claude_seen(&self, id: Option<&str>) -> Result<()> {
        let c = self.conn.lock();
        match id {
            Some(i) => c.execute("UPDATE claude_events SET seen=1 WHERE id=?1", [i])?,
            None => c.execute("UPDATE claude_events SET seen=1", [])?,
        };
        Ok(())
    }

    // ── claude sessions (notch tray) ────────────────────────────────────────
    /// Upsert a session's latest state; any new event un-dismisses it. `end` removes it.
    pub fn apply_claude_event(&self, e: &ClaudeEvent, status: Option<&str>) -> Result<()> {
        let c = self.conn.lock();
        match status {
            None => {
                c.execute("DELETE FROM claude_sessions WHERE session_id=?1", [&e.session_id])?;
            }
            Some(st) => {
                c.execute(
                    "INSERT INTO claude_sessions (session_id,project,cwd,status,message,updated_at,app_bundle,terminal,dismissed,transcript)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9)
                     ON CONFLICT(session_id) DO UPDATE SET project=?2, cwd=?3, status=?4,
                       message=CASE WHEN ?5='' THEN message ELSE ?5 END, updated_at=?6,
                       app_bundle=COALESCE(?7, app_bundle), terminal=COALESCE(?8, terminal), dismissed=0,
                       transcript=COALESCE(?9, transcript)",
                    params![e.session_id, e.project, e.cwd, st, e.message, e.at, e.app_bundle, e.terminal, e.transcript_path],
                )?;
            }
        }
        Ok(())
    }

    /// Visible sessions, most recent first; stale ones (>12 h) are dropped.
    pub fn list_claude_sessions(&self) -> Result<Vec<ClaudeSession>> {
        let cutoff = (Local::now() - Duration::hours(12)).to_rfc3339();
        let c = self.conn.lock();
        c.execute("DELETE FROM claude_sessions WHERE updated_at < ?1", [&cutoff])?;
        let mut st = c.prepare(
            "SELECT session_id,project,cwd,status,message,updated_at,app_bundle,terminal,transcript FROM claude_sessions
             WHERE dismissed=0 ORDER BY updated_at DESC LIMIT 20",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(ClaudeSession {
                    session_id: r.get(0)?,
                    project: r.get(1)?,
                    cwd: r.get(2)?,
                    status: r.get(3)?,
                    message: r.get(4)?,
                    updated_at: r.get(5)?,
                    app_bundle: r.get(6)?,
                    terminal: r.get(7)?,
                    transcript_path: r.get(8)?,
                    source: {
                        let id: String = r.get(0)?;
                        match id.split_once(':') {
                            Some((p, _)) if !p.is_empty() && !p.contains('/') => p.to_string(),
                            _ => "claude".to_string(),
                        }
                    },
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Mark a "working" session finished (no Stop event arrived but its transcript went quiet).
    pub fn settle_claude_session(&self, id: &str, message: &str) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE claude_sessions SET status='done', message=CASE WHEN ?2='' THEN message ELSE ?2 END, updated_at=?3
             WHERE session_id=?1 AND status='working'",
            params![id, message, now()],
        )?;
        Ok(())
    }

    /// A "done" session whose transcript moved again: Claude carried on after its Stop.
    pub fn revive_claude_session(&self, id: &str) -> Result<()> {
        self.conn.lock().execute(
            "UPDATE claude_sessions SET status='working', updated_at=?2 WHERE session_id=?1 AND status='done'",
            params![id, now()],
        )?;
        Ok(())
    }

    pub fn get_claude_session(&self, id: &str) -> Result<Option<ClaudeSession>> {
        Ok(self.list_claude_sessions()?.into_iter().find(|s| s.session_id == id))
    }

    pub fn dismiss_claude_session(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("UPDATE claude_sessions SET dismissed=1 WHERE session_id=?1", [id])?;
        Ok(())
    }

    // ── Flo Vault ─────────────────────────────────────────────────────────────
    pub fn vault_upsert(&self, id: &str, title: &str, kind: &str, content: &str) -> Result<()> {
        let n = now();
        self.conn.lock().execute(
            "INSERT INTO vault_notes (id,title,kind,content,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?5)
             ON CONFLICT(id) DO UPDATE SET title=?2,
               kind=CASE WHEN vault_notes.kind='topic' THEN ?3 ELSE vault_notes.kind END,
               content=CASE WHEN ?4='' THEN vault_notes.content ELSE ?4 END, updated_at=?5",
            params![id, title, kind, content, n],
        )?;
        Ok(())
    }

    pub fn vault_link(&self, source: &str, target: &str, kind: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT OR IGNORE INTO vault_links (source,target,kind) VALUES (?1,?2,?3)",
            params![source, target, kind],
        )?;
        Ok(())
    }

    pub fn vault_clear_links(&self, source: &str, kind: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM vault_links WHERE source=?1 AND kind=?2", params![source, kind])?;
        Ok(())
    }

    pub fn vault_get(&self, id: &str) -> Result<Option<VaultNote>> {
        let c = self.conn.lock();
        let row = c
            .query_row(
                "SELECT id,title,kind,content,created_at,updated_at FROM vault_notes WHERE id=?1",
                [id],
                |r| {
                    Ok(VaultNote {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        kind: r.get(2)?,
                        content: r.get(3)?,
                        created_at: r.get(4)?,
                        updated_at: r.get(5)?,
                        outlinks: vec![],
                        backlinks: vec![],
                    })
                },
            )
            .optional()?;
        let Some(mut n) = row else { return Ok(None) };
        drop(c);
        n.outlinks = self.vault_neighbors(id, true)?;
        n.backlinks = self.vault_neighbors(id, false)?;
        Ok(Some(n))
    }

    fn vault_neighbors(&self, id: &str, outgoing: bool) -> Result<Vec<VaultNode>> {
        let c = self.conn.lock();
        let sql = if outgoing {
            "SELECT n.id,n.title,n.kind,n.content,n.updated_at FROM vault_links l JOIN vault_notes n ON n.id=l.target WHERE l.source=?1"
        } else {
            "SELECT n.id,n.title,n.kind,n.content,n.updated_at FROM vault_links l JOIN vault_notes n ON n.id=l.source WHERE l.target=?1"
        };
        let mut st = c.prepare(sql)?;
        let rows = st
            .query_map([id], |r| {
                let content: String = r.get(3)?;
                let kind: String = r.get(2)?;
                Ok(VaultNode {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    summary: crate::text::truncate_chars(content.trim().lines().next().unwrap_or(""), 100),
                    color: Some(crate::vault::kind_color(&kind).to_string()),
                    kind,
                    updated_at: r.get(4)?,
                    degree: 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn vault_graph(&self) -> Result<VaultGraph> {
        let c = self.conn.lock();
        let mut deg: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        let mut links = vec![];
        {
            let mut st = c.prepare("SELECT source,target,kind FROM vault_links")?;
            for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                let (s, t, k) = row?;
                *deg.entry(s.clone()).or_default() += 1;
                *deg.entry(t.clone()).or_default() += 1;
                links.push(VaultLink { source: s, target: t, kind: k });
            }
        }
        let mut st = c.prepare("SELECT id,title,kind,content,updated_at FROM vault_notes")?;
        let nodes = st
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let kind: String = r.get(2)?;
                let content: String = r.get(3)?;
                Ok(VaultNode {
                    degree: *deg.get(&id).unwrap_or(&0),
                    summary: crate::text::truncate_chars(content.trim().lines().next().unwrap_or(""), 100),
                    color: Some(crate::vault::kind_color(&kind).to_string()),
                    id,
                    title: r.get(1)?,
                    kind,
                    updated_at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(VaultGraph { nodes, links })
    }

    pub fn vault_search(&self, q: &str) -> Result<Vec<VaultNode>> {
        let c = self.conn.lock();
        let like = format!("%{}%", q.replace('%', ""));
        let mut st = c.prepare(
            "SELECT id,title,kind,content,updated_at FROM vault_notes WHERE title LIKE ?1 OR content LIKE ?1 ORDER BY updated_at DESC LIMIT 50",
        )?;
        let rows = st
            .query_map([like], |r| {
                let kind: String = r.get(2)?;
                let content: String = r.get(3)?;
                Ok(VaultNode {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    summary: crate::text::truncate_chars(content.trim().lines().next().unwrap_or(""), 100),
                    color: Some(crate::vault::kind_color(&kind).to_string()),
                    kind,
                    updated_at: r.get(4)?,
                    degree: 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn vault_delete(&self, id: &str) -> Result<()> {
        let c = self.conn.lock();
        c.execute("DELETE FROM vault_links WHERE source=?1 OR target=?1", [id])?;
        c.execute("DELETE FROM vault_notes WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn vault_count(&self) -> Result<u32> {
        Ok(self.conn.lock().query_row("SELECT COUNT(*) FROM vault_notes", [], |r| r.get(0))?)
    }

    // ── context library ─────────────────────────────────────────────────────
    pub fn add_context_doc(&self, title: &str, content: &str) -> Result<ContextDoc> {
        let id = new_id();
        let title = if title.trim().is_empty() { crate::text::truncate_chars(content.lines().next().unwrap_or("Context"), 60) } else { title.trim().to_string() };
        self.conn.lock().execute(
            "INSERT INTO context_docs (id,title,content,enabled,pinned,created_at) VALUES (?1,?2,?3,1,0,?4)",
            params![id, title, content, now()],
        )?;
        Ok(self.list_context_docs()?.into_iter().find(|d| d.id == id).expect("inserted"))
    }

    pub fn list_context_docs(&self) -> Result<Vec<ContextDoc>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT id,title,content,enabled,pinned,created_at FROM context_docs ORDER BY pinned DESC, created_at DESC")?;
        let rows = st
            .query_map([], |r| {
                let content: String = r.get(2)?;
                let chars = content.chars().count() as u64;
                Ok(ContextDoc {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    chars,
                    tokens: chars.div_ceil(4),
                    enabled: r.get::<_, i32>(3)? != 0,
                    pinned: r.get::<_, i32>(4)? != 0,
                    created_at: r.get(5)?,
                    preview: crate::text::truncate_chars(&content.split_whitespace().collect::<Vec<_>>().join(" "), 160),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_context_content(&self, id: &str) -> Result<Option<String>> {
        let c = self.conn.lock();
        Ok(c.query_row("SELECT content FROM context_docs WHERE id=?1", [id], |r| r.get(0)).optional()?)
    }

    /// (title, content, pinned) of every enabled doc.
    pub fn enabled_context(&self) -> Result<Vec<(String, String, bool)>> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT title,content,pinned FROM context_docs WHERE enabled=1 ORDER BY pinned DESC, created_at DESC")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i32>(2)? != 0)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_context_doc(&self, id: &str, title: Option<&str>, enabled: Option<bool>, pinned: Option<bool>, content: Option<&str>) -> Result<()> {
        let c = self.conn.lock();
        if let Some(t) = title {
            c.execute("UPDATE context_docs SET title=?2 WHERE id=?1", params![id, t])?;
        }
        if let Some(e) = enabled {
            c.execute("UPDATE context_docs SET enabled=?2 WHERE id=?1", params![id, e as i32])?;
        }
        if let Some(p) = pinned {
            c.execute("UPDATE context_docs SET pinned=?2 WHERE id=?1", params![id, p as i32])?;
        }
        if let Some(t) = content {
            c.execute("UPDATE context_docs SET content=?2 WHERE id=?1", params![id, t])?;
        }
        Ok(())
    }

    pub fn delete_context_doc(&self, id: &str) -> Result<()> {
        self.conn.lock().execute("DELETE FROM context_docs WHERE id=?1", [id])?;
        Ok(())
    }

    // ── attention ───────────────────────────────────────────────────────────
    pub fn last_snapshot(&self, key: &str) -> Result<Option<String>> {
        let c = self.conn.lock();
        Ok(c.query_row("SELECT text FROM attention_snapshots WHERE window_key=?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn save_snapshot(&self, key: &str, app: &str, text: &str) -> Result<()> {
        self.conn.lock().execute(
            "INSERT INTO attention_snapshots VALUES (?1,?2,?3,?4)
             ON CONFLICT(window_key) DO UPDATE SET text=?3, at=?4",
            params![key, app, text, now()],
        )?;
        Ok(())
    }

    // ── assistant log ───────────────────────────────────────────────────────
    /// Log an exchange. Without a `thread_id` it joins the thread of the previous exchange when that
    /// was at most `THREAD_GAP_MINUTES` earlier, else it starts a thread (id = its own id). The
    /// chosen thread is written back into `r` so the emitted event carries it.
    pub fn insert_assistant(&self, r: &mut AssistantResponse) -> Result<()> {
        let c = self.conn.lock();
        backfill_threads(&c)?;
        if r.thread_id.is_none() {
            let prev: Option<(String, Option<String>)> = c
                .query_row(
                    "SELECT created_at, thread_id FROM assistant_log WHERE id != ?1 ORDER BY created_at DESC, id DESC LIMIT 1",
                    [&r.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            r.thread_id = Some(match prev {
                Some((at, Some(t))) if within_thread_gap(&at, &r.created_at) => t,
                _ => r.id.clone(),
            });
        }
        c.execute(
            "INSERT OR REPLACE INTO assistant_log(id, created_at, json, thread_id) VALUES (?1,?2,?3,?4)",
            params![r.id, r.created_at, serde_json::to_string(r)?, r.thread_id],
        )?;
        Ok(())
    }

    /// The newest `limit` exchanges, oldest first.
    pub fn list_assistant(&self, limit: u32) -> Result<Vec<AssistantResponse>> {
        self.list_assistant_page(None, None, limit)
    }

    /// One page of exchanges (all, or one thread), oldest first: the newest `limit` that are older
    /// than the exchange `before` (an id; None = the latest). Load older history by passing the
    /// first id of the previous page.
    pub fn list_assistant_page(&self, thread: Option<&str>, before: Option<&str>, limit: u32) -> Result<Vec<AssistantResponse>> {
        let c = self.conn.lock();
        backfill_threads(&c)?;
        let mut st = c.prepare(
            "SELECT json, thread_id FROM assistant_log
             WHERE (?1 IS NULL OR thread_id = ?1)
               AND (?2 IS NULL
                    OR created_at < (SELECT created_at FROM assistant_log WHERE id = ?2)
                    OR (created_at = (SELECT created_at FROM assistant_log WHERE id = ?2) AND id < ?2))
             ORDER BY created_at DESC, id DESC LIMIT ?3",
        )?;
        let rows = st
            .query_map(params![thread, before, limit], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
            .filter_map(|row| {
                let (j, t) = row.ok()?;
                let mut a: AssistantResponse = serde_json::from_str(&j).ok()?;
                a.thread_id = t.or(a.thread_id);
                Some(a)
            })
            .collect::<Vec<AssistantResponse>>();
        Ok(rows.into_iter().rev().collect())
    }

    /// Threads, most recently active first. `query` keeps threads where any question or answer
    /// contains it (case-insensitive for ASCII).
    pub fn list_assistant_threads(&self, limit: u32, query: Option<&str>) -> Result<Vec<AssistantThread>> {
        let c = self.conn.lock();
        backfill_threads(&c)?;
        let pattern = query.map(str::trim).filter(|q| !q.is_empty()).map(|q| {
            let esc = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            format!("%{esc}%")
        });
        let mut st = c.prepare(
            "SELECT thread_id, MIN(created_at), MAX(created_at), COUNT(*),
               (SELECT json_extract(f.json, '$.query') FROM assistant_log f
                 WHERE f.thread_id = a.thread_id ORDER BY f.created_at, f.id LIMIT 1)
             FROM assistant_log a
             WHERE thread_id IS NOT NULL
             GROUP BY thread_id
             HAVING ?2 IS NULL OR SUM((COALESCE(json_extract(json, '$.query'), '') || ' ' || COALESCE(json_extract(json, '$.reply'), '')) LIKE ?2 ESCAPE '\\') > 0
             ORDER BY MAX(created_at) DESC LIMIT ?1",
        )?;
        let rows = st
            .query_map(params![limit, pattern], |r| {
                Ok(AssistantThread {
                    id: r.get(0)?,
                    created_at: r.get(1)?,
                    updated_at: r.get(2)?,
                    count: r.get(3)?,
                    title: crate::text::truncate_chars(r.get::<_, Option<String>>(4)?.unwrap_or_default().trim(), 80),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The question of a logged exchange.
    pub fn assistant_query(&self, id: &str) -> Result<Option<String>> {
        let c = self.conn.lock();
        let j: Option<String> = c.query_row("SELECT json FROM assistant_log WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(j.and_then(|j| serde_json::from_str::<AssistantResponse>(&j).ok()).map(|a| a.query))
    }

    /// The thread an exchange belongs to.
    pub fn assistant_thread_of(&self, id: &str) -> Result<Option<String>> {
        let c = self.conn.lock();
        Ok(c.query_row("SELECT thread_id FROM assistant_log WHERE id = ?1", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    // ── analytics ───────────────────────────────────────────────────────────
    pub fn analytics(&self, days: u32, typing_wpm: u32) -> Result<Analytics> {
        let since = (Local::now() - Duration::days(400)).to_rfc3339();
        let dictations = self.dictations_since(&since)?;
        let todos = self.list_todos()?;
        let notes = self.list_notes()?;
        Ok(compute_analytics(&dictations, &todos, &notes, days, typing_wpm, Local::now().date_naive()))
    }
}

fn parse_day(ts: &str) -> Option<(NaiveDate, u32)> {
    DateTime::parse_from_rfc3339(ts).ok().map(|d| {
        let l = d.with_timezone(&Local);
        (l.date_naive(), l.hour())
    })
}

/// Pure analytics over rows. `days` = size of the daily series ending `today`.
pub fn compute_analytics(dictations: &[Dictation], todos: &[Todo], notes: &[Note], days: u32, typing_wpm: u32, today: NaiveDate) -> Analytics {
    let days = days.max(1);
    let start = today - Duration::days(days as i64 - 1);
    let mut daily: Vec<DailyStat> = (0..days)
        .map(|i| DailyStat { day: (start + Duration::days(i as i64)).format("%Y-%m-%d").to_string(), ..Default::default() })
        .collect();
    let idx = |d: NaiveDate| -> Option<usize> {
        if d < start || d > today {
            None
        } else {
            Some((d - start).num_days() as usize)
        }
    };

    let mut a = Analytics { hourly: vec![0; 24], ..Default::default() };
    let mut apps: HashMap<String, u64> = HashMap::new();
    let mut speak_ms: u64 = 0;
    let mut active_days = std::collections::HashSet::new();

    for d in dictations {
        let Some((day, hour)) = parse_day(&d.created_at) else { continue };
        active_days.insert(day);
        let Some(i) = idx(day) else { continue };
        let w = d.words as u64;
        if d.mode == Mode::Assistant {
            daily[i].assistant += 1;
        } else {
            daily[i].dictations += 1;
            daily[i].words += w;
            a.total_words += w;
            a.total_dictations += 1;
            a.hourly[hour as usize] += w;
            speak_ms += d.duration_ms;
            *apps.entry(d.app.clone()).or_default() += w;
        }
    }
    for t in todos {
        if t.status == "done" {
            if let Some((day, _)) = t.completed_at.as_deref().and_then(parse_day) {
                if let Some(i) = idx(day) {
                    daily[i].todos_done += 1;
                    a.todos_done += 1;
                }
            }
        } else if t.status == "open" || t.status == "snoozed" {
            a.todos_open += 1;
        }
    }
    for n in notes.iter().filter(|n| n.kind == "meeting") {
        if let Some((day, _)) = parse_day(&n.created_at) {
            active_days.insert(day);
            if let Some(i) = idx(day) {
                let m = n.duration_sec / 60.0;
                daily[i].meeting_min += m;
                a.meeting_minutes += m;
            }
        }
    }

    a.avg_wpm = if speak_ms > 0 { (a.total_words as f64) / (speak_ms as f64 / 60_000.0) } else { 0.0 };
    let typing_min = a.total_words as f64 / typing_wpm.max(1) as f64;
    let speaking_min = speak_ms as f64 / 60_000.0;
    a.minutes_saved = (typing_min - speaking_min).max(0.0);

    // streak: consecutive active days ending today (or yesterday)
    let mut streak = 0;
    let mut d = if active_days.contains(&today) { today } else { today - Duration::days(1) };
    while active_days.contains(&d) {
        streak += 1;
        d -= Duration::days(1);
    }
    a.streak_days = streak;

    let mut top: Vec<AppWords> = apps.into_iter().map(|(app, words)| AppWords { app, words }).collect();
    top.sort_by(|x, y| y.words.cmp(&x.words).then(x.app.cmp(&y.app)));
    top.truncate(6);
    a.top_apps = top;
    a.daily = daily;
    a.avg_wpm = (a.avg_wpm * 10.0).round() / 10.0;
    a.minutes_saved = (a.minutes_saved * 10.0).round() / 10.0;
    a.meeting_minutes = (a.meeting_minutes * 10.0).round() / 10.0;
    a
}

fn row_dictation(r: &Row) -> rusqlite::Result<Dictation> {
    let mode: String = r.get(3)?;
    Ok(Dictation {
        id: r.get(0)?,
        created_at: r.get(1)?,
        app: r.get(2)?,
        mode: match mode.as_str() {
            "assistant" => Mode::Assistant,
            "meeting" => Mode::Meeting,
            _ => Mode::Dictation,
        },
        raw_text: r.get(4)?,
        final_text: r.get(5)?,
        words: r.get(6)?,
        duration_ms: r.get(7)?,
        latency_ms: r.get(8)?,
    })
}

fn row_todo(r: &Row) -> rusqlite::Result<Todo> {
    Ok(Todo {
        id: r.get(0)?,
        title: r.get(1)?,
        reason: r.get(2)?,
        person: r.get(3)?,
        app: r.get(4)?,
        source: r.get(5)?,
        status: r.get(6)?,
        project_id: r.get(7)?,
        due: r.get(8)?,
        confidence: r.get(9)?,
        created_at: r.get(10)?,
        completed_at: r.get(11)?,
        remind_at: r.get::<_, Option<String>>(12).unwrap_or(None),
        note_id: r.get::<_, Option<String>>("note_id").unwrap_or(None),
    })
}

fn row_note(r: &Row) -> rusqlite::Result<Note> {
    let transcript: String = r.get(4)?;
    let items: String = r.get(6)?;
    Ok(Note {
        id: r.get(0)?,
        title: r.get(1)?,
        kind: r.get(2)?,
        project_id: r.get(3)?,
        transcript: serde_json::from_str(&transcript).unwrap_or_default(),
        summary: r.get(5)?,
        action_items: serde_json::from_str(&items).unwrap_or_default(),
        duration_sec: r.get(7)?,
        created_at: r.get(8)?,
        live: r.get::<_, i32>(9)? != 0,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn dictionary_recent_lists_newest_first() {
        let db = super::Db::open_in_memory().unwrap();
        db.add_dictionary("zeta", Some("Zeta")).unwrap();
        db.add_dictionary("alpha", Some("Alpha")).unwrap();
        db.add_dictionary("tory", Some("Tauri")).unwrap();
        let words: Vec<String> = db.list_dictionary_recent().unwrap().into_iter().map(|d| d.word).collect();
        assert_eq!(words, vec!["tory", "alpha", "zeta"]);
    }


    #[test]
    fn skills_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let s = db
            .save_skill(&Skill {
                name: "Upwork proposal".into(),
                triggers: "proposal for this job".into(),
                instructions: "250-350 words, cite 2 matching projects, end with one question".into(),
                platforms: vec!["upwork".into(), "browser".into()],
                mode: "write".into(),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        assert!(!s.id.is_empty());
        let mut edited = s.clone();
        edited.mode = "do".into();
        edited.enabled = false;
        db.save_skill(&edited).unwrap();
        db.bump_skill_use(&s.id).unwrap();
        let got = db.list_skills().unwrap().into_iter().find(|x| x.id == s.id).unwrap();
        assert_eq!(got.mode, "do");
        assert!(!got.enabled);
        assert_eq!(got.uses, 1);
        assert_eq!(got.platforms, vec!["upwork".to_string(), "browser".to_string()]);
        db.delete_skill(&s.id).unwrap();
        assert!(db.list_skills().unwrap().is_empty());
    }

    #[test]
    fn skill_schedule_and_last_run() {
        let db = Db::open_in_memory().unwrap();
        let base = Skill { name: "Digest".into(), instructions: "Summarise".into(), ..Default::default() };
        // invalid cron is refused
        assert!(db.save_skill(&Skill { schedule: Some("every day".into()), ..base.clone() }).is_err());
        // blank = none
        let s = db.save_skill(&Skill { schedule: Some("  ".into()), ..base.clone() }).unwrap();
        assert_eq!(s.schedule, None);
        let mut s = db.save_skill(&Skill { schedule: Some(" 0 9 * * 1-5 ".into()), ..base }).unwrap();
        assert_eq!(s.schedule.as_deref(), Some("0 9 * * 1-5"));
        db.set_skill_last_run(&s.id, "2026-11-09T09:00:00+05:30").unwrap();
        // saving the skill from the editor keeps last_run
        s.name = "Daily digest".into();
        s.last_run = None;
        let got = db.save_skill(&s).unwrap();
        assert_eq!(got.last_run.as_deref(), Some("2026-11-09T09:00:00+05:30"));
        assert_eq!(got.name, "Daily digest");
    }


    #[test]
    fn todos_are_filed_under_their_clients_project() {
        let db = Db::open_in_memory().unwrap();
        let p = db.create_project("Website rebuild", Some("SaaS site from scratch")).unwrap();
        db.update_project_client(&p.id, Some("Fang Studio"), Some("fang@studio.cn, WeChat"), Some("Ayushi, SOW")).unwrap();
        let got = db.list_projects().unwrap().into_iter().find(|x| x.id == p.id).unwrap();
        assert_eq!(got.client.as_deref(), Some("Fang Studio"));
        assert_eq!(got.keywords.as_deref(), Some("Ayushi, SOW"));
        let t = db.add_todo("Prepare plan and SOW with Ayushi", "meeting", None, None).unwrap();
        let saved = db.list_todos().unwrap().into_iter().find(|x| x.id == t.id).unwrap();
        assert_eq!(saved.project_id.as_deref(), Some(p.id.as_str()));
        // clearing a field
        db.update_project_client(&p.id, Some(""), None, None).unwrap();
        assert!(db.list_projects().unwrap().into_iter().find(|x| x.id == p.id).unwrap().client.is_none());
    }


    #[test]
    fn a_deadline_in_the_words_sets_due_and_reminder() {
        let db = Db::open_in_memory().unwrap();
        let t = db.add_todo("Send the deck to Rahul tomorrow at 3pm", "meeting", None, None).unwrap();
        let saved = db.list_todos().unwrap().into_iter().find(|x| x.id == t.id).unwrap();
        let due = chrono::DateTime::parse_from_rfc3339(saved.due.as_deref().expect("due set")).unwrap();
        assert_eq!(due.format("%H:%M").to_string(), "15:00");
        let remind = chrono::DateTime::parse_from_rfc3339(saved.remind_at.as_deref().expect("reminder set")).unwrap();
        assert_eq!((due - remind).num_minutes(), 5);
        // no deadline in the words → nothing invented
        let u = db.add_todo("Prepare plan and SOW", "meeting", None, None).unwrap();
        assert!(db.list_todos().unwrap().into_iter().find(|x| x.id == u.id).unwrap().due.is_none());
    }

    #[test]
    fn backfill_dates_old_todos_from_when_they_were_written() {
        let db = Db::open_in_memory().unwrap();
        // written on Saturday 7 Nov: "next Monday" means 9 Nov, whenever the backfill runs
        let t = Todo {
            id: new_id(),
            title: "Client: Send requirements to Naman by next Monday".into(),
            source: "meeting".into(),
            status: "open".into(),
            created_at: "2026-11-07T08:06:00+05:30".into(),
            ..Default::default()
        };
        // insert as an old row without a due date (as before this change)
        db.conn.lock().execute(
            "INSERT INTO todos (id,title,source,status,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![t.id, t.title, t.source, t.status, t.created_at],
        ).unwrap();
        assert_eq!(db.backfill_due_dates().unwrap(), 1);
        let due = db.list_todos().unwrap().into_iter().find(|x| x.id == t.id).unwrap().due.unwrap();
        assert!(due.starts_with("2026-11-09T10:00"), "{due}");
        assert_eq!(db.backfill_due_dates().unwrap(), 0); // idempotent
    }

    use super::*;

    fn dict(ts: &str, app: &str, words: u32, ms: u64, mode: Mode) -> Dictation {
        Dictation {
            id: new_id(),
            created_at: ts.into(),
            app: app.into(),
            mode,
            raw_text: String::new(),
            final_text: String::new(),
            words,
            duration_ms: ms,
            latency_ms: 300,
        }
    }

    fn local_ts(date: NaiveDate, hour: u32) -> String {
        date.and_hms_opt(hour, 0, 0).unwrap().and_local_timezone(Local).unwrap().to_rfc3339()
    }

    #[test]
    fn reminders_fire_five_minutes_early() {
        let due = "2026-11-06T15:00:00+05:30";
        let r = Db::remind_at_for(Some(due)).unwrap();
        let rt = chrono::DateTime::parse_from_rfc3339(&r).unwrap();
        let dt = chrono::DateTime::parse_from_rfc3339(due).unwrap();
        assert_eq!((dt - rt).num_minutes(), 5);
        // date-only → 9:55 local that day
        let d = chrono::DateTime::parse_from_rfc3339(&Db::remind_at_for(Some("2026-11-06")).unwrap()).unwrap().with_timezone(&Local);
        assert_eq!(d.format("%Y-%m-%d %H:%M").to_string(), "2026-11-06 09:55");
        assert!(Db::remind_at_for(None).is_none());
        assert!(Db::remind_at_for(Some("soon")).is_none());
    }

    #[test]
    fn due_reminders_compare_instants_not_text() {
        let db = Db::open_in_memory().unwrap();
        // an hour ago in UTC ("Z"), and an hour ahead at a far-west offset: as text these
        // compare the wrong way round against a local "+05:30" now
        let past_utc = (chrono::Utc::now() - Duration::hours(1)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let fut_west = (chrono::Utc::now() + Duration::hours(1)).with_timezone(&chrono::FixedOffset::west_opt(11 * 3600).unwrap()).to_rfc3339();
        let a = db.add_todo("call the bank", "voice", None, None).unwrap();
        let b = db.add_todo("water the plants", "voice", None, None).unwrap();
        db.set_remind(&a.id, Some(&past_utc)).unwrap();
        db.set_remind(&b.id, Some(&fut_west)).unwrap();
        let ids: Vec<_> = db.due_reminders().unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![a.id.clone()]);
        db.mark_reminded(&a.id).unwrap();
        assert!(db.due_reminders().unwrap().is_empty());
    }

    #[test]
    fn date_only_due_gets_a_future_reminder_but_never_a_stale_one() {
        let db = Db::open_in_memory().unwrap();
        let tomorrow = (Local::now() + Duration::days(1)).format("%Y-%m-%d").to_string();
        let yesterday = (Local::now() - Duration::days(1)).format("%Y-%m-%d").to_string();
        let mk = |title: &str, due: &str| Todo {
            id: new_id(),
            title: title.into(),
            source: "screen".into(),
            status: "open".into(),
            due: Some(due.into()),
            created_at: now(),
            ..Default::default()
        };
        let a = mk("reply to Priya", &tomorrow);
        let b = mk("old thing", &yesterday);
        db.insert_todo(&a).unwrap();
        db.insert_todo(&b).unwrap();
        let all = db.list_todos().unwrap();
        let ra = all.iter().find(|t| t.id == a.id).unwrap().remind_at.clone().expect("reminder for tomorrow");
        assert!(ra.contains("T09:55"), "{ra}");
        assert!(all.iter().find(|t| t.id == b.id).unwrap().remind_at.is_none());
    }

    #[test]
    fn auto_capture_remembers_open_done_and_deleted_todos() {
        let db = Db::open_in_memory().unwrap();
        let open = db.add_todo("Reply to Rahul about the invoice", "attention", None, None).unwrap();
        let done = db.add_todo("Pay the electricity bill", "attention", None, None).unwrap();
        db.update_todo(&done.id, Some("done"), None, None).unwrap();
        let noise = db.add_todo("Update your Slack status", "attention", None, None).unwrap();
        let mine = db.add_todo("Buy milk", "voice", None, None).unwrap();
        db.delete_todo(&noise.id).unwrap();
        db.delete_todo(&mine.id).unwrap();
        let seen = db.capture_seen_titles().unwrap();
        assert!(seen.contains(&open.title) && seen.contains(&done.title), "{seen:?}");
        // an auto to-do you deleted does not come back the next time it is on screen
        assert!(seen.contains(&"Update your Slack status".to_string()), "{seen:?}");
        // deleting your own to-do teaches nothing
        assert!(!seen.contains(&"Buy milk".to_string()));
    }

    #[test]
    fn snooze_rearms_a_reminder() {
        let db = Db::open_in_memory().unwrap();
        let a = db.add_todo("call the bank", "voice", None, None).unwrap();
        db.set_remind(&a.id, Some(&(Local::now() - Duration::minutes(2)).to_rfc3339())).unwrap();
        assert_eq!(db.due_reminders().unwrap().len(), 1);
        db.mark_reminded(&a.id).unwrap();
        db.set_remind(&a.id, Some(&(Local::now() + Duration::minutes(10)).to_rfc3339())).unwrap();
        assert!(db.due_reminders().unwrap().is_empty());
        db.set_remind(&a.id, Some(&(Local::now() - Duration::seconds(1)).to_rfc3339())).unwrap();
        assert_eq!(db.due_reminders().unwrap().len(), 1);
    }

    #[test]
    fn project_todo_crud_and_counts() {
        let db = Db::open_in_memory().unwrap();
        let p = db.create_project("Apollo", Some("Launch")).unwrap();
        let t = db.add_todo("Send deck", "voice", Some(p.id.clone()), None).unwrap();
        db.add_todo("Book venue", "voice", Some(p.id.clone()), None).unwrap();
        db.update_todo(&t.id, Some("done"), None, None).unwrap();
        let p2 = db.get_project(&p.id).unwrap().unwrap();
        assert_eq!((p2.open_todos, p2.done_todos), (1, 1));
        assert_eq!(db.find_project("apollo").unwrap().unwrap().id, p.id);
        db.delete_project(&p.id).unwrap();
        assert!(db.list_todos().unwrap().iter().all(|t| t.project_id.is_none()));
    }

    #[test]
    fn notes_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        let n = Note {
            id: new_id(),
            title: "Sync".into(),
            kind: "meeting".into(),
            project_id: None,
            transcript: vec![MeetingSegment { t: 1.0, text: "hi".into(), speaker: None }],
            summary: "- a".into(),
            action_items: vec!["x".into()],
            duration_sec: 120.0,
            created_at: now(),
            live: true,
        };
        db.upsert_note(&n).unwrap();
        let mut n2 = n.clone();
        n2.live = false;
        n2.summary = "- b".into();
        db.upsert_note(&n2).unwrap();
        let got = db.get_note(&n.id).unwrap().unwrap();
        assert_eq!(got.summary, "- b");
        assert!(!got.live);
        assert_eq!(got.transcript.len(), 1);
    }

    #[test]
    fn claude_events_seen() {
        let db = Db::open_in_memory().unwrap();
        let e = ClaudeEvent {
            id: new_id(),
            kind: "stop".into(),
            session_id: "s".into(),
            project: "Flo".into(),
            cwd: "/x/Flo".into(),
            message: "Done".into(),
            at: now(),
            seen: false,
            app_bundle: Some("com.microsoft.VSCode".into()),
            terminal: Some("vscode".into()),
            transcript_path: None,
        };
        db.insert_claude_event(&e).unwrap();
        assert_eq!(db.list_claude_events(1).unwrap()[0].app_bundle.as_deref(), Some("com.microsoft.VSCode"));
        db.mark_claude_seen(None).unwrap();
        assert!(db.list_claude_events(10).unwrap()[0].seen);
    }

    #[test]
    fn claude_sessions_lifecycle() {
        let db = Db::open_in_memory().unwrap();
        let mut e = ClaudeEvent {
            id: new_id(),
            kind: "prompt".into(),
            session_id: "s1".into(),
            project: "Flo".into(),
            cwd: "/x/Flo".into(),
            message: String::new(),
            at: now(),
            seen: false,
            app_bundle: Some("/Applications/Visual Studio Code.app".into()),
            terminal: None,
            transcript_path: None,
        };
        db.apply_claude_event(&e, Some("working")).unwrap();
        e.message = "Built it".into();
        e.app_bundle = None;
        db.apply_claude_event(&e, Some("done")).unwrap();
        let s = db.list_claude_sessions().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].status.as_str(), s[0].message.as_str()), ("done", "Built it"));
        assert_eq!(s[0].app_bundle.as_deref(), Some("/Applications/Visual Studio Code.app")); // kept
        db.dismiss_claude_session("s1").unwrap();
        assert!(db.list_claude_sessions().unwrap().is_empty());
        db.apply_claude_event(&e, Some("waiting_reply")).unwrap(); // new event → back in tray
        assert_eq!(db.list_claude_sessions().unwrap().len(), 1);
        db.apply_claude_event(&e, None).unwrap(); // SessionEnd
        assert!(db.list_claude_sessions().unwrap().is_empty());
        // settle: a working session with a quiet transcript becomes done
        db.apply_claude_event(&e, Some("working")).unwrap();
        db.settle_claude_session("s1", "All tests pass").unwrap();
        let s = db.list_claude_sessions().unwrap();
        assert_eq!((s[0].status.as_str(), s[0].message.as_str()), ("done", "All tests pass"));
    }

    #[test]
    fn vault_graph_and_links() {
        let db = Db::open_in_memory().unwrap();
        db.vault_upsert("apollo", "Apollo", "project", "Launch [[Rahul]] owns invoice").unwrap();
        db.vault_upsert("rahul", "Rahul", "person", "").unwrap();
        db.vault_link("apollo", "rahul", "wiki").unwrap();
        let g = db.vault_graph().unwrap();
        assert_eq!(g.nodes.len(), 2);
        assert_eq!(g.links.len(), 1);
        assert_eq!(g.nodes.iter().find(|n| n.id == "apollo").unwrap().degree, 1);
        let note = db.vault_get("rahul").unwrap().unwrap();
        assert_eq!(note.backlinks.len(), 1);
        assert_eq!(note.backlinks[0].id, "apollo");
        assert_eq!(db.vault_search("invoice").unwrap().len(), 1);
        db.vault_delete("apollo").unwrap();
        assert_eq!(db.vault_graph().unwrap().links.len(), 0);
    }

    #[test]
    fn context_library_crud() {
        let db = Db::open_in_memory().unwrap();
        let d = db.add_context_doc("", "# About me\nI'm Naman, I reply briefly and warmly.").unwrap();
        assert_eq!(d.title, "# About me");
        assert!(d.enabled && !d.pinned && d.tokens > 0);
        db.update_context_doc(&d.id, Some("About me"), None, Some(true), None).unwrap();
        db.add_context_doc("Off", "ignored").map(|o| db.update_context_doc(&o.id, None, Some(false), None, None)).unwrap().unwrap();
        let en = db.enabled_context().unwrap();
        assert_eq!(en.len(), 1);
        assert_eq!((en[0].0.as_str(), en[0].2), ("About me", true));
        db.delete_context_doc(&d.id).unwrap();
        assert!(db.enabled_context().unwrap().is_empty());
    }

    #[test]
    fn timestamps_are_millisecond_rfc3339() {
        let t = now();
        // e.g. 2026-11-05T14:50:12.345+05:30 — 3 fractional digits
        let frac = t.split('.').nth(1).unwrap();
        assert!(frac.len() >= 3 && frac[..3].chars().all(|c| c.is_ascii_digit()) && !frac[3..4].chars().all(|c| c.is_ascii_digit()));
    }

    fn ask(q: &str, at: &str) -> AssistantResponse {
        AssistantResponse {
            id: new_id(),
            query: q.to_string(),
            reply: format!("reply to {q}"),
            actions: vec![],
            results: vec![],
            created_at: at.to_string(),
            mode: "quick".into(),
            sources: vec![],
            thread_id: None,
            source: None,
        }
    }

    fn queries(l: &[AssistantResponse]) -> Vec<&str> {
        l.iter().map(|r| r.query.as_str()).collect()
    }

    #[test]
    fn assistant_threads_start_after_a_30_minute_gap() {
        let db = Db::open_in_memory().unwrap();
        let mut a = ask("a", "2026-11-05T10:00:00.000+05:30");
        let mut b = ask("b", "2026-11-05T10:29:00.000+05:30");
        let mut c = ask("c", "2026-11-05T11:00:00.000+05:30"); // 31 min after b
        for r in [&mut a, &mut b, &mut c] {
            db.insert_assistant(r).unwrap();
        }
        assert_eq!(a.thread_id.as_deref(), Some(a.id.as_str()));
        assert_eq!(b.thread_id, a.thread_id);
        assert_eq!(c.thread_id.as_deref(), Some(c.id.as_str()));
        let t = db.list_assistant_threads(10, None).unwrap();
        assert_eq!(t.len(), 2);
        // newest thread first, titled by its first question
        assert_eq!((t[0].title.as_str(), t[0].count), ("c", 1));
        assert_eq!((t[1].title.as_str(), t[1].count), ("a", 2));
        assert_eq!(t[1].updated_at, "2026-11-05T10:29:00.000+05:30");
    }

    #[test]
    fn assistant_explicit_thread_wins_over_the_gap_rule() {
        let db = Db::open_in_memory().unwrap();
        let mut a = ask("a", "2026-11-05T10:00:00.000+05:30");
        db.insert_assistant(&mut a).unwrap();
        // "New thread": the caller starts a thread 1 minute later
        let mut b = ask("b", "2026-11-05T10:01:00.000+05:30");
        b.thread_id = Some(b.id.clone());
        db.insert_assistant(&mut b).unwrap();
        // a follow-up typed into the older thread a day later stays in it
        let mut c = ask("c", "2026-11-06T10:00:00.000+05:30");
        c.thread_id = a.thread_id.clone();
        db.insert_assistant(&mut c).unwrap();
        assert_eq!(queries(&db.list_assistant_page(a.thread_id.as_deref(), None, 10).unwrap()), vec!["a", "c"]);
        assert_eq!(queries(&db.list_assistant_page(b.thread_id.as_deref(), None, 10).unwrap()), vec!["b"]);
        assert_eq!(db.assistant_thread_of(&c.id).unwrap(), a.thread_id);
    }

    #[test]
    fn assistant_page_is_newest_n_oldest_first_and_pages_backwards() {
        let db = Db::open_in_memory().unwrap();
        let mut ids = vec![];
        for i in 0..7 {
            let mut r = ask(&format!("q{i}"), &format!("2026-11-05T10:0{i}:00.000+05:30"));
            db.insert_assistant(&mut r).unwrap();
            ids.push(r.id);
        }
        // the newest 3, shown oldest-first so the latest is at the bottom
        let p1 = db.list_assistant_page(None, None, 3).unwrap();
        assert_eq!(queries(&p1), vec!["q4", "q5", "q6"]);
        let p2 = db.list_assistant_page(None, Some(&p1[0].id), 3).unwrap();
        assert_eq!(queries(&p2), vec!["q1", "q2", "q3"]);
        let p3 = db.list_assistant_page(None, Some(&p2[0].id), 3).unwrap();
        assert_eq!(queries(&p3), vec!["q0"]);
        assert!(db.list_assistant_page(None, Some(&p3[0].id), 3).unwrap().is_empty());
        // rows carry their thread id
        assert!(p1.iter().all(|r| r.thread_id.is_some()));
    }

    #[test]
    fn assistant_threads_backfill_old_rows_by_the_gap_rule() {
        let db = Db::open_in_memory().unwrap();
        // rows written before threads existed: no thread_id column value, json without it
        db.with_conn(|c| {
            for (id, at) in [("o1", "2026-11-01T09:00:00.000+05:30"), ("o2", "2026-11-01T09:10:00.000+05:30"), ("o3", "2026-11-02T09:00:00.000+05:30")] {
                let r = AssistantResponse { id: id.into(), ..ask(id, at) };
                c.execute("INSERT INTO assistant_log(id, created_at, json) VALUES (?1,?2,?3)", params![id, at, serde_json::to_string(&r).unwrap()]).unwrap();
            }
        });
        let t = db.list_assistant_threads(10, None).unwrap();
        assert_eq!(t.iter().map(|t| (t.id.as_str(), t.count)).collect::<Vec<_>>(), vec![("o3", 1), ("o1", 2)]);
        // a new ask 5 minutes after the last old one joins its thread
        let mut n = ask("n", "2026-11-02T09:05:00.000+05:30");
        db.insert_assistant(&mut n).unwrap();
        assert_eq!(n.thread_id.as_deref(), Some("o3"));
    }

    #[test]
    fn assistant_threads_search_questions_and_answers() {
        let db = Db::open_in_memory().unwrap();
        let mut a = ask("What's blocked on Apollo?", "2026-11-01T09:00:00.000+05:30");
        let mut b = ask("Weather in Pune", "2026-11-03T09:00:00.000+05:30");
        db.insert_assistant(&mut a).unwrap();
        db.insert_assistant(&mut b).unwrap();
        let hit = db.list_assistant_threads(10, Some("apollo")).unwrap();
        assert_eq!(hit.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), vec!["What's blocked on Apollo?"]);
        assert_eq!(db.list_assistant_threads(10, Some("reply to weather")).unwrap().len(), 1);
        assert_eq!(db.list_assistant_threads(10, Some("50%")).unwrap().len(), 0);
    }

    #[test]
    fn assistant_thread_assignment_is_pure_and_keeps_existing_ids() {
        let rows = vec![
            ("a".to_string(), "2026-11-01T09:00:00+05:30".to_string(), None),
            ("b".to_string(), "2026-11-01T09:30:00+05:30".to_string(), None), // exactly 30 min: same thread
            ("c".to_string(), "2026-11-01T10:01:00+05:30".to_string(), Some("x".to_string())),
            ("d".to_string(), "2026-11-01T10:02:00+05:30".to_string(), None),
            ("e".to_string(), "not a date".to_string(), None),
        ];
        assert_eq!(
            assign_threads(&rows),
            vec![("a".into(), "a".into()), ("b".into(), "a".into()), ("d".into(), "x".into()), ("e".into(), "e".into())]
        );
    }

    #[test]
    fn assistant_log_oldest_first() {
        let db = Db::open_in_memory().unwrap();
        for (i, q) in ["first", "second"].iter().enumerate() {
            db.insert_assistant(&mut AssistantResponse {
                id: new_id(),
                query: q.to_string(),
                reply: "ok".into(),
                actions: vec![],
                results: vec![],
                created_at: format!("2026-11-05T10:0{i}:00+05:30"),
                mode: "quick".into(),
                sources: vec![],
                thread_id: None,
                source: None,
            })
            .unwrap();
        }
        let l = db.list_assistant(10).unwrap();
        assert_eq!(l.iter().map(|r| r.query.as_str()).collect::<Vec<_>>(), vec!["first", "second"]);
    }

    #[test]
    fn analytics_math() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 5).unwrap();
        let y = today - Duration::days(1);
        let ds = vec![
            dict(&local_ts(today, 9), "Slack", 60, 30_000, Mode::Dictation),
            dict(&local_ts(today, 9), "Mail", 40, 30_000, Mode::Dictation),
            dict(&local_ts(y, 14), "Slack", 100, 60_000, Mode::Dictation),
            dict(&local_ts(y, 14), "Flo", 5, 3_000, Mode::Assistant),
        ];
        let a = compute_analytics(&ds, &[], &[], 7, 40, today);
        assert_eq!(a.total_words, 200);
        assert_eq!(a.total_dictations, 3);
        assert_eq!(a.avg_wpm, 100.0); // 200 words / 2 min
        assert_eq!(a.minutes_saved, 3.0); // 5 min typing - 2 min speaking
        assert_eq!(a.streak_days, 2);
        assert_eq!(a.daily.len(), 7);
        assert_eq!(a.daily[6].words, 100);
        assert_eq!(a.daily[5].assistant, 1);
        assert_eq!(a.top_apps[0], AppWords { app: "Slack".into(), words: 160 });
        assert_eq!(a.hourly[9], 100);
    }
}
