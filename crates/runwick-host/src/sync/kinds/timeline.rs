//! `timeline/<project>/memo.json` (the checklist plus a compatibility memo projection). Observed
//! events are rebuilt from records on each computer and are not written here. Day summaries
//! that older versions wrote under `timeline/<project>/summaries/` are left alone.

use super::ts_text;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const DIR: &str = "timeline";

pub fn memo_path(project: Uuid) -> String {
    format!("{DIR}/{project}/memo.json")
}

pub fn memo_project(path: &str) -> Option<Uuid> {
    let project = super::uuid_at(path, 1)?;
    (memo_path(project) == path).then_some(project)
}

pub fn checklist_only(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(fields) = v.as_object_mut() {
        fields.remove("memo");
    }
    v
}

pub fn render(c: &Connection, out: &mut BTreeMap<String, Value>) -> rusqlite::Result<()> {
    let synced = super::projects::SYNCED;
    let mut st = c.prepare(&format!(
        "SELECT n.project_id, n.items, n.updated_at FROM project_notes n JOIN projects p ON p.id = n.project_id
         WHERE {synced}"
    ))?;
    let rows = st.query_map([], |r| {
        let project: Uuid = r.get(0)?;
        let items: Value = serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_else(|_| json!([]));
        let memo = crate::notes::read(c, crate::notes::legacy_id(project))?.map_or_else(String::new, |n| n.body);
        Ok((
            memo_path(project),
            json!({
                "project_id": project.to_string(),
                "memo": crate::notes::legacy_body(&memo),
                "items": items,
                "updated_at": r.get::<_, String>(2)?,
            }),
        ))
    })?;
    for row in rows {
        let (p, v) = row?;
        out.insert(p, v);
    }
    Ok(())
}

pub fn apply(c: &Connection, path: &str, merged: Option<&Value>) -> Result<(), String> {
    // The checklist is not deleted by people; a missing file changes nothing.
    let Some(v) = merged else { return Ok(()) };
    let project = memo_project(path).ok_or("알 수 없는 타임라인 파일이에요")?;
    let db = |e: rusqlite::Error| e.to_string();
    if !super::project_exists(c, project).map_err(db)? {
        return Err("프로젝트가 아직 없어요".into());
    }
    let items = v.get("items").cloned().unwrap_or_else(|| json!([]));
    if !items.is_array() {
        return Err("남은 일 목록 형식이 아니에요".into());
    }
    c.execute(
        "INSERT INTO project_notes (project_id, items, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(project_id) DO UPDATE SET items = excluded.items,
             updated_at = excluded.updated_at",
        params![project, items.to_string(), ts_text(v, "updated_at")?],
    )
    .map_err(db)?;
    Ok(())
}
