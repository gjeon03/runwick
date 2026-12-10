//! Tables of removed features: the project wiki and automatic AI work (removed 2026-12-10).
//!
//! Nothing reads or writes them any more, but their migrations shipped: they still run, in
//! their old place, on a new store because later migrations (sync triggers) refer to these
//! tables. Rows in existing stores are left as they are.

use crate::store::Migration;

pub const WIKI: &[Migration] = &[(
    "0101_wiki",
    "CREATE TABLE wiki_pages (
        id BLOB PRIMARY KEY,
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        slug TEXT NOT NULL,
        title TEXT NOT NULL,
        created_by TEXT NOT NULL,
        status TEXT NOT NULL,
        sources TEXT NOT NULL DEFAULT '[]',
        tags TEXT NOT NULL DEFAULT '[]',
        version INTEGER NOT NULL,
        hash TEXT NOT NULL,
        file_mtime INTEGER NOT NULL DEFAULT 0,
        file_size INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        -- The file was removed outside Runwick; versions stay for history.
        deleted INTEGER NOT NULL DEFAULT 0,
        UNIQUE (project_id, slug)
    );
    CREATE TABLE wiki_versions (
        page_id BLOB NOT NULL REFERENCES wiki_pages(id) ON DELETE CASCADE,
        version INTEGER NOT NULL,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        saved_by TEXT NOT NULL,
        note TEXT,
        saved_at TEXT NOT NULL,
        PRIMARY KEY (page_id, version)
    );
    CREATE TABLE wiki_proposals (
        id BLOB PRIMARY KEY,
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        -- NULL proposes a new page.
        page_id BLOB REFERENCES wiki_pages(id) ON DELETE CASCADE,
        base_version INTEGER,
        base_body TEXT,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        rationale TEXT NOT NULL,
        sources TEXT NOT NULL DEFAULT '[]',
        decision_flag TEXT,
        status TEXT NOT NULL,
        job_id BLOB,
        created_at TEXT NOT NULL,
        decided_at TEXT
    );
    CREATE INDEX wiki_proposals_project ON wiki_proposals(project_id, status);
    CREATE TABLE wiki_dismissed (
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        a TEXT NOT NULL,
        b TEXT NOT NULL,
        created_at TEXT NOT NULL,
        PRIMARY KEY (project_id, a, b)
    );",
)];

pub const JOBS: &[Migration] = &[(
    "0102_jobs",
    "CREATE TABLE jobs (
        id BLOB PRIMARY KEY,
        kind TEXT NOT NULL,
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        -- auto | requested
        origin TEXT NOT NULL,
        reason TEXT NOT NULL,
        target TEXT NOT NULL DEFAULT '{}',
        status TEXT NOT NULL,
        held_reason TEXT,
        attempts INTEGER NOT NULL DEFAULT 0,
        retry_at TEXT,
        created_at TEXT NOT NULL,
        started_at TEXT,
        finished_at TEXT,
        result TEXT,
        error TEXT,
        provider TEXT,
        model TEXT,
        duration_ms INTEGER
    );
    CREATE INDEX jobs_project ON jobs(project_id, created_at);
    CREATE INDEX jobs_status ON jobs(status);
    CREATE TABLE automation (
        project_id BLOB PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        wiki INTEGER NOT NULL DEFAULT 0,
        timeline INTEGER NOT NULL DEFAULT 0,
        timeline_since TEXT,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE job_cursors (
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        key TEXT NOT NULL DEFAULT '',
        value TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (project_id, kind, key)
    );",
)];
