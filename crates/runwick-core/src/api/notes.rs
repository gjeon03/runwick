//! Personal Markdown notes, scoped to a project or to the global memo.

use crate::Ts;
use crate::api::projects::{ById, ProjectId};
use crate::{method, rpc::topic};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Note {
    pub id: Uuid,
    pub project_id: Option<ProjectId>,
    pub title: String,
    pub body: String,
    pub position: i64,
    pub created_at: Ts,
    pub updated_at: Ts,
}

pub const NOTES_PAGE_SIZE: usize = 8;

fn default_page_size() -> usize {
    NOTES_PAGE_SIZE
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListNotes {
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_page_size")]
    pub limit: usize,
}

impl Default for ListNotes {
    fn default() -> Self {
        Self { project_id: None, offset: 0, limit: default_page_size() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateNote {
    pub project_id: Option<ProjectId>,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateNote {
    pub id: Uuid,
    /// Revision returned by the last read or successful update.
    pub updated_at: Ts,
    pub title: Option<String>,
    pub body: Option<String>,
    pub position: Option<i64>,
}

method!(NotesList, "notes.list", ListNotes => Vec<Note>, [topic::NOTES]);
method!(NotesGet, "notes.get", ById => Note, [topic::NOTES]);
method!(NotesCreate, "notes.create", CreateNote => Note);
method!(NotesUpdate, "notes.update", UpdateNote => Note);
method!(NotesDelete, "notes.delete", ById => ());
