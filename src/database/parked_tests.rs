use super::*;

#[test]
fn restore_preserves_linked_review_and_requires_the_original_place() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE tasks(id,lifecycle,attention,updated_at);
         CREATE TABLE target_links(link_id,source_task_id,successor_task_id,disposition);
         CREATE TABLE target_parking_sources(link_id,task_id,attempt_id);
         CREATE TABLE parked_claims(id,task_id,attempt_id);
         CREATE TABLE restored_parked_claims(claim_id,evidence);
         INSERT INTO tasks VALUES('source','awaiting_review','none','t'),('next','backlog','none','t');
         INSERT INTO target_links VALUES('link','source','next','held');
         INSERT INTO target_parking_sources VALUES('link','source','attempt');
         INSERT INTO parked_claims VALUES('place','source','attempt');",
    )?;
    let attention = |task: &str| {
        db.query_row("SELECT attention FROM tasks WHERE id=?1", [task], |r| {
            r.get::<_, String>(0)
        })
    };
    pause_restored_tasks(&db, "hold", false)?;
    assert_eq!(attention("source")?, "none");
    assert_eq!(attention("next")?, "pause_requested");
    assert!(require_restored_links(&db).is_err());
    db.execute(
        "INSERT INTO restored_parked_claims VALUES('place','proof')",
        [],
    )?;
    require_restored_links(&db)?;
    pause_restored_tasks(&db, "release", true)?;
    assert_eq!(attention("source")?, "none");
    assert_eq!(attention("next")?, "paused");
    db.execute("UPDATE parked_claims SET attempt_id='other'", [])?;
    assert!(require_restored_links(&db).is_err());
    Ok(())
}
