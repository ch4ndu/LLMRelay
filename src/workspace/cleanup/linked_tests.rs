use super::*;

#[test]
fn legacy_parking_reads_do_not_require_target_tables() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../migrations/001_initial.sql"))?;
    for installed in [false, true] {
        if installed {
            db.execute_batch(include_str!("../../workflow/progression.sql"))?;
        }
        assert!(!replacement_protected(&db, "ordinary")?);
        assert_eq!(
            crate::scheduler::run_controls::sources_parked(&db, "ordinary")?,
            installed
        );
        assert!(matches!(
            parked(&db, "absent")
                .unwrap_err()
                .downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::QueryReturnedNoRows)
        ));
    }
    Ok(())
}

#[test]
fn missing_parking_evidence_never_unlocks_a_linked_source() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE workspace_cleanup(task_id,remaining_count,state,intent);
         CREATE TABLE target_links(source_task_id,successor_task_id,disposition);
         INSERT INTO target_links VALUES('source','draft','held'),
            ('previous','reserved','consumed'),('original','unused','retired');",
    )?;
    for task in ["source", "draft", "previous", "unused"] {
        assert!(replacement_protected(&db, task)?);
        assert!(allow_version_change(&db, task).is_err());
    }
    for task in ["reserved", "original"] {
        assert!(!replacement_protected(&db, task)?);
        allow_version_change(&db, task)?;
    }
    Ok(())
}
