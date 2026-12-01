use super::*;

fn project(store: &Store) -> ProjectId {
    let id = Uuid::now_v7();
    store
        .with(|c| {
            c.execute(
                "INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'notes', '/notes', ?2)",
                params![id, ts_to_sql(&runwick_core::now())],
            )
        })
        .unwrap();
    id
}

fn edit(note: &Note, body: &str) -> UpdateNote {
    UpdateNote { id: note.id, updated_at: note.updated_at, title: None, body: Some(body.into()), position: None }
}

#[test]
fn project_notes_have_stable_order_and_conflicting_revisions_return_current() {
    let store = Store::open_in_memory().unwrap();
    let project = project(&store);
    let add = |title: &str| {
        create(&store, CreateNote { project_id: Some(project), title: title.into(), body: String::new() }).unwrap()
    };
    let a = add("첫째");
    let b = add("둘째");
    assert_eq!(list(&store, Some(project)).unwrap(), vec![a.clone(), b.clone()]);
    let moved =
        update(&store, UpdateNote { position: Some(-1), title: Some("위로 이동".into()), ..edit(&b, "# Markdown\n") })
            .unwrap();
    assert!(moved.updated_at > b.updated_at);
    assert_eq!(list(&store, Some(project)).unwrap(), vec![moved.clone(), a.clone()]);
    let edited = update(&store, edit(&moved, "두 번째 편집")).unwrap();
    assert!(edited.updated_at > moved.updated_at);
    let error = update(&store, edit(&moved, "오래된 편집")).unwrap_err();
    assert_eq!(error.code, codes::CONFLICT);
    assert_eq!(error.data, Some(serde_json::json!({ "current": edited })));
    assert_eq!(get(&store, b.id).unwrap(), edited);
    delete(&store, b.id).unwrap();
    assert_eq!(get(&store, b.id).unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(list(&store, Some(project)).unwrap(), vec![a]);
}

#[test]
fn global_note_is_lazy_and_cannot_be_duplicated_or_deleted() {
    let store = Store::open_in_memory().unwrap();
    assert!(get(&store, GLOBAL_ID).is_err());
    let first = list(&store, None).unwrap();
    assert_eq!(first.len(), 1);
    let existing =
        create(&store, CreateNote { project_id: None, title: "다른 제목".into(), body: "다른 본문".into() }).unwrap();
    assert_eq!(first, vec![existing.clone()]);
    let updated = update(&store, edit(&existing, "새 본문")).unwrap();
    assert_eq!(list(&store, None).unwrap(), vec![updated.clone()]);
    assert_eq!(delete(&store, updated.id).unwrap_err().code, codes::INVALID);
    assert_eq!(get(&store, updated.id).unwrap(), updated);
    assert_eq!(Store::open_in_memory().map(|other| list(&other, None).unwrap()[0].id).unwrap(), existing.id);
}

#[test]
fn title_limit_counts_characters_and_body_limit_counts_bytes() {
    let store = Store::open_in_memory().unwrap();
    let project = project(&store);
    let title = "한".repeat(MAX_TITLE);
    let body = "é".repeat(MAX_BODY / 2);
    let note =
        create(&store, CreateNote { project_id: Some(project), title: title.clone(), body: body.clone() }).unwrap();
    for (title, body) in
        [(" ".into(), String::new()), (format!("{title}한"), String::new()), (title, format!("{body}x"))]
    {
        let error = create(&store, CreateNote { project_id: Some(project), title, body }).unwrap_err();
        assert_eq!(error.code, codes::INVALID);
    }
    assert_eq!(update(&store, edit(&note, &format!("{body}x"))).unwrap_err().code, codes::INVALID);
    assert_eq!(get(&store, note.id).unwrap(), note);
}

#[test]
fn note_pages_preserve_order_and_fit_even_when_every_body_byte_needs_escaping() {
    use runwick_core::rpc::{Message, ResBody};
    use runwick_core::wire::Frame;
    let store = Store::open_in_memory().unwrap();
    let project_id = Some(project(&store));
    let body = "\0".repeat(MAX_BODY);
    let notes: Vec<_> = (0..NOTES_PAGE_SIZE + 2)
        .map(|i| create(&store, CreateNote { project_id, title: format!("메모 {i}"), body: body.clone() }).unwrap())
        .collect();
    let params: ListNotes = serde_json::from_value(serde_json::json!({ "project_id": project_id })).unwrap();
    assert_eq!(params.limit, NOTES_PAGE_SIZE);
    let first = list_page(&store, params).unwrap();
    assert_eq!(first, notes[..NOTES_PAGE_SIZE]);
    let frame = Frame::Message(Message::Res { id: 1, body: ResBody::Ok(serde_json::to_value(first).unwrap()) });
    assert!(frame.encode().is_ok());
    let next = list_page(&store, ListNotes { project_id, offset: NOTES_PAGE_SIZE, limit: usize::MAX }).unwrap();
    assert_eq!(next, notes[NOTES_PAGE_SIZE..]);
    assert_eq!(list_page(&store, ListNotes { project_id, limit: 0, offset: 1 }).unwrap(), notes[1..2]);
    assert!(list_page(&store, ListNotes { project_id, offset: usize::MAX, ..Default::default() }).unwrap().is_empty());
}
