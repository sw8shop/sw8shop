//! What must survive a daemon: its generation, projects, addons and agents.

use crate::{
    agent::{AgentRow, Start},
    portable::{AgentSettings, Session},
};
use rusqlite::{
    Connection, Error::FromSqlConversionFailure, OptionalExtension, Result, Row, params, types::Type,
};
use std::{collections::BTreeMap, fs::OpenOptions, path::Path};
use sw8_platform::Private;
use sw8_protocol::{
    AgentId, ProjectId, TerminalId,
    client::{Error, ErrorCode, Project, ProjectState},
};

const SCHEMA: &str = "
CREATE TABLE daemon (one INTEGER PRIMARY KEY CHECK (one = 1), generation INTEGER NOT NULL);
CREATE TABLE project (
    id BLOB PRIMARY KEY NOT NULL, name TEXT NOT NULL, root TEXT NOT NULL UNIQUE
);
CREATE TABLE agent (
    id BLOB PRIMARY KEY NOT NULL, project BLOB NOT NULL REFERENCES project,
    name TEXT NOT NULL, provider TEXT NOT NULL,
    terminal BLOB, unsent_input INTEGER NOT NULL DEFAULT 0,
    UNIQUE (project, name)
);
-- The conversation that the first start of an agent opened.
CREATE TABLE agent_origin (
    agent BLOB PRIMARY KEY NOT NULL REFERENCES agent, session TEXT NOT NULL
);
CREATE TABLE agent_state (
    agent BLOB PRIMARY KEY NOT NULL REFERENCES agent,
    options TEXT NOT NULL DEFAULT '{}', session TEXT, used INTEGER NOT NULL DEFAULT 0,
    copied INTEGER NOT NULL DEFAULT 0, expected TEXT, setup TEXT
);
CREATE TABLE addon_release (
    source TEXT NOT NULL, addon TEXT NOT NULL, version TEXT NOT NULL, digest TEXT NOT NULL,
    installed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY (source, addon, version)
);
CREATE TABLE project_off (project BLOB PRIMARY KEY NOT NULL REFERENCES project);
-- Stopped by hand: no start by itself until a start by hand. Also of an agent that never ran here, so
-- without a row in `agent`.
CREATE TABLE agent_off (agent BLOB PRIMARY KEY NOT NULL, project BLOB NOT NULL);
";

/// Type, name and statement of each table and index.
type Table = (String, String, Option<String>);

fn tables(db: &Connection) -> Result<Vec<Table>> {
    let mut all = db.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
    all.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
}

/// A project without a row in `project_off` is on.
const PROJECT: &str =
    "SELECT id, name, root, EXISTS (SELECT 1 FROM project_off WHERE project = project.id) FROM project";

pub struct Db(Connection);

impl Db {
    /// There are no migrations: the tables of another version stop the daemon here, before a statement
    /// that fits only them fails in the middle of a start.
    pub fn open(path: &Path) -> std::result::Result<Db, Error> {
        // SQLite would create the file with the umask. If this fails, the open below says why.
        let _ = OpenOptions::new().create(true).append(true).private().open(path);
        let create = |db: &Connection| db.execute_batch(&format!("BEGIN; {SCHEMA} COMMIT;"));
        let db = Connection::open(path).map_err(crate::internal)?;
        let found = tables(&db).map_err(crate::internal)?;
        if found.is_empty() {
            create(&db).map_err(crate::internal)?;
            return Ok(Db(db));
        }
        let fresh = Connection::open_in_memory().map_err(crate::internal)?;
        create(&fresh).map_err(crate::internal)?;
        if found != tables(&fresh).map_err(crate::internal)? {
            let message = format!(
                "{} was made by another version of sw8shop and does not fit this one. Move it away: \
                 sw8shop then makes a new one, and `sw8shop project open FOLDER` brings back each project \
                 with its agents and their conversations",
                path.display()
            );
            return Err(Error::new(ErrorCode::Internal, message));
        }
        Ok(Db(db))
    }

    pub fn next_generation(&self) -> Result<u64> {
        self.0
            .query_row(
                "INSERT INTO daemon VALUES (1, 1)
                 ON CONFLICT DO UPDATE SET generation = generation + 1 RETURNING generation",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|g| g as u64)
    }

    /// The folder at `root` says that it is this project, so no other one is there any more.
    pub fn place_project(&self, id: ProjectId, name: &str, root: &str) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        // Its terminals still need the row. No folder has such a path.
        self.0.execute(
            "UPDATE project SET root = 'gone:' || hex(id) WHERE root = ? AND id <> ?",
            params![root, id],
        )?;
        self.0.execute(
            "INSERT INTO project VALUES (?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, root = excluded.root",
            params![id, name, root],
        )?;
        transaction.commit()
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        self.0.prepare(&format!("{PROJECT} ORDER BY rowid"))?.query_map([], project)?.collect()
    }

    pub fn project(&self, id: ProjectId) -> Result<Option<Project>> {
        self.0.query_row(&format!("{PROJECT} WHERE id = ?"), [id], project).optional()
    }

    /// With its agents. Nothing of it may run.
    pub fn forget_project(&self, id: ProjectId) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        for change in [
            "DELETE FROM agent_origin WHERE agent IN (SELECT id FROM agent WHERE project = ?)",
            "DELETE FROM agent_state WHERE agent IN (SELECT id FROM agent WHERE project = ?)",
            "DELETE FROM agent_off WHERE project = ?",
            "DELETE FROM agent WHERE project = ?",
            "DELETE FROM project_off WHERE project = ?",
            "DELETE FROM project WHERE id = ?",
        ] {
            self.0.execute(change, [id])?;
        }
        transaction.commit()
    }

    pub fn forget_agent(&self, id: AgentId) -> Result<()> {
        let transaction = self.0.unchecked_transaction()?;
        for change in [
            "DELETE FROM agent_origin WHERE agent = ?",
            "DELETE FROM agent_state WHERE agent = ?",
            "DELETE FROM agent_off WHERE agent = ?",
            "DELETE FROM agent WHERE id = ?",
        ] {
            self.0.execute(change, [id])?;
        }
        transaction.commit()
    }

    pub fn set_agent_off(&self, project: ProjectId, agent: AgentId, off: bool) -> Result<()> {
        match off {
            true => self.0.execute(
                "INSERT INTO agent_off (agent, project) VALUES (?, ?) ON CONFLICT DO NOTHING",
                params![agent, project],
            ),
            false => self.0.execute("DELETE FROM agent_off WHERE agent = ?", [agent]),
        }
        .map(drop)
    }

    pub fn is_agent_off(&self, agent: AgentId) -> Result<bool> {
        self.0.query_row("SELECT EXISTS (SELECT 1 FROM agent_off WHERE agent = ?)", [agent], |r| r.get(0))
    }

    pub fn set_off(&self, project: ProjectId, off: bool) -> Result<()> {
        let change = match off {
            true => "INSERT INTO project_off VALUES (?) ON CONFLICT DO NOTHING",
            false => "DELETE FROM project_off WHERE project = ?",
        };
        self.0.execute(change, [project]).map(drop)
    }

    /// The content that this version had when it was first installed, also if it is gone by now.
    pub fn release_digest(&self, source: &str, addon: &str, version: &str) -> Result<Option<String>> {
        self.0
            .query_row(
                "SELECT digest FROM addon_release WHERE source = ? AND addon = ? AND version = ?",
                [source, addon, version],
                |r| r.get(0),
            )
            .optional()
    }

    /// The addon and version of each release that this computer ever had.
    pub fn releases(&self, source: &str) -> Result<Vec<(String, String)>> {
        self.0
            .prepare("SELECT addon, version FROM addon_release WHERE source = ?")?
            .query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    /// The first content of a version stays.
    pub fn add_release(&self, source: &str, addon: &str, version: &str, digest: &str) -> Result<()> {
        self.0
            .execute(
                "INSERT INTO addon_release (source, addon, version, digest) VALUES (?, ?, ?, ?)
                 ON CONFLICT DO NOTHING",
                [source, addon, version, digest],
            )
            .map(drop)
    }

    /// It is gone from this computer, and the next one of that version can have other content.
    pub fn forget_release(&self, source: &str, addon: &str, version: &str) -> Result<()> {
        let forget = "DELETE FROM addon_release WHERE source = ? AND addon = ? AND version = ?";
        self.0.execute(forget, [source, addon, version]).map(drop)
    }

    /// What is stored on this computer, see `agents`.
    pub fn stored_agents(&self) -> Result<Vec<AgentRow>> {
        self.0
            .prepare(
                "SELECT id, project, name, provider, terminal, unsent_input, options, session,
                 used, copied, agent_state.expected, setup
                 FROM agent JOIN agent_state ON agent = id ORDER BY agent.rowid",
            )?
            .query_map([], |r| {
                let options = serde_json::from_str(&r.get::<_, String>(6)?);
                let (session, copied) = (r.get::<_, Option<String>>(7)?, r.get(9)?);
                let settings = AgentSettings {
                    id: r.get(0)?,
                    name: r.get(2)?,
                    archived: false,
                    favorite: false,
                    provider: r.get(3)?,
                    model: None,
                    effort: None,
                    auto_compact: None,
                    cleared: vec![],
                    limit: None,
                    continued: false,
                    folder: None,
                    used: r.get(8)?,
                    session: session.map(|id| Session { id, copied }),
                };
                let mut row = settings.row(r.get(1)?, None);
                row.agent.options = options.map_err(|e| FromSqlConversionFailure(6, Type::Text, e.into()))?;
                row.agent.terminal = r.get(4)?;
                row.unsent_input = r.get(5)?;
                row.expected = r.get(10)?;
                row.setup = r.get(11)?;
                Ok(row)
            })?
            .collect()
    }

    /// Each agent with its project and its last terminal.
    pub fn owners(&self) -> Result<Vec<(AgentId, ProjectId, Option<TerminalId>)>> {
        self.0
            .prepare("SELECT id, project, terminal FROM agent")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }

    /// Only the first one counts: later the CLI can open another conversation, also one of somebody else.
    pub fn saw_origin(&self, agent: AgentId, session: &str) -> Result<()> {
        let insert = "INSERT OR IGNORE INTO agent_origin (agent, session) VALUES (?, ?)";
        self.0.execute(insert, params![agent, session]).map(drop)
    }

    pub fn origin(&self, agent: AgentId) -> Result<Option<String>> {
        let select = "SELECT session FROM agent_origin WHERE agent = ?";
        self.0.query_row(select, [agent], |r| r.get(0)).optional()
    }

    /// Input may be in the input box of the CLI.
    pub fn set_unsent(&self, agent: AgentId, unsent: bool) -> Result<()> {
        self.0.execute("UPDATE agent SET unsent_input = ? WHERE id = ?", params![unsent, agent]).map(drop)
    }

    /// `None`: this computer never started it.
    pub fn stored_project(&self, agent: AgentId) -> Result<Option<ProjectId>> {
        self.0.query_row("SELECT project FROM agent WHERE id = ?", [agent], |r| r.get(0)).optional()
    }

    /// For a later time when the folder of its project cannot be read.
    pub fn store_agent(&self, row: &AgentRow) -> Result<()> {
        let a = &row.agent;
        let options = serde_json::to_string(&row.agent.options).expect("strings always serialize");
        let transaction = self.0.unchecked_transaction()?;
        // The names in the folder count. Another agent can have had this one before.
        self.0.execute(
            "UPDATE agent SET name = hex(id) WHERE project = ? AND name = ? AND id <> ?",
            params![a.project, a.name, a.id],
        )?;
        self.0.execute(
            "INSERT INTO agent (id, project, name, provider) VALUES (?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, provider = excluded.provider",
            params![a.id, a.project, a.name, a.provider],
        )?;
        self.0.execute(
            "INSERT INTO agent_state (agent, options, session, used, copied)
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (agent) DO UPDATE SET
             options = excluded.options, session = excluded.session, used = excluded.used,
             copied = excluded.copied",
            params![a.id, options, a.native_session, row.used, row.copied],
        )?;
        transaction.commit()
    }

    /// The conversation that the options of the agent belong to.
    pub fn store_session(&self, agent: AgentId, session: Option<&str>) -> Result<()> {
        let update = "UPDATE agent_state SET session = ? WHERE agent = ?";
        self.0.execute(update, params![session, agent]).map(drop)
    }

    pub fn has_all_sessions(&self) -> Result<bool> {
        self.0.query_row("PRAGMA user_version", [], |r| Ok(r.get::<_, i64>(0)? > 0))
    }

    pub fn set_all_sessions(&self) -> Result<()> {
        self.0.pragma_update(None, "user_version", 1)
    }

    /// Before its CLI starts: a later daemon then finds the events of this start, and the promise to
    /// open that conversation.
    pub fn start(&self, terminal: TerminalId, start: &Start) -> Result<()> {
        let Start { agent, expected, setup, .. } = start;
        let transaction = self.0.unchecked_transaction()?;
        self.0.execute(
            "UPDATE agent SET terminal = ?, unsent_input = 0 WHERE id = ?",
            params![terminal, agent],
        )?;
        self.0.execute(
            "UPDATE agent_state SET expected = ?, setup = ? WHERE agent = ?",
            params![expected, setup, agent],
        )?;
        transaction.commit()
    }
}

fn project(r: &Row) -> Result<Project> {
    let state = if r.get(3)? { ProjectState::Off } else { ProjectState::On };
    Ok(Project {
        id: r.get(0)?,
        name: r.get(1)?,
        root: r.get::<_, String>(2)?.into(),
        state,
        problem: None,
        attention: BTreeMap::new(),
        continue_after_limit: None,
    })
}
