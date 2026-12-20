use super::*;
use std::path::Path;

fn fixture() -> Result<Store> {
    let store = Store::open(Path::new(":memory:"))?;
    store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','Project','/unavailable','repo-p','base','now','now'),('q','Other','/other','repo-q','base','now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES('t','p','Photo order','in_progress','now','now'),
           ('later','p','Default sort','in_progress','now','now'),('secret','q','Other','in_progress','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
            SELECT id,id,id,'planning','1234567890123456789012345678901234567890',1,'running','now','now' FROM tasks;
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
            VALUES('codex','t','explorer','codex',1,1,'running','a','now','now'),
                  ('claude','t','code_reviewer','claude',1,1,'running','b','now','now'),
                  ('agy','later','manager','agy',1,1,'running','c','now','now'),
                  ('other','secret','explorer','codex',1,1,'running','d','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            SELECT id,id,provider,'running','{}','1','epoch','now','now' FROM role_generations;
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
           VALUES('a','a','codex','codex','complete','Sort is stable','[\"src/Albums.swift\",\"/home/user/secret.txt\"]','{}','2026-12-02T11:00:00Z'),
           ('b','b','other','other','complete','Different project','[]','{}','2026-12-02T12:00:00Z'),
           ('c','c','claude','claude','complete','Sort can reset','[]','{}','2026-12-03T11:00:00Z'),
           ('d','d','codex','codex','complete','token=private-data','[]','{}','2026-12-03T12:00:00Z');")?;
    Ok(store)
}

fn query() -> LedgerQuery {
    LedgerQuery {
        project_id: "p".into(),
        ..Default::default()
    }
}

#[test]
fn scoped_search_keeps_conflicts_hides_secrets_and_follows_corrections() -> Result<()> {
    let store = fixture()?;
    let page = read(&store, query())?;
    assert_eq!(page["entries"].as_array().unwrap().len(), 3);
    assert_eq!(page["entries"][0]["withheld"], true);
    assert_eq!(page["entries"][1]["provider"], "claude");
    assert_eq!(page["entries"][2]["provider"], "codex");
    assert_eq!(page["entries"][2]["files"], json!(["src/Albums.swift"]));
    assert!(!page.to_string().contains("private-data"));
    assert!(!page.to_string().contains("Different project"));
    assert_eq!(
        read(
            &store,
            LedgerQuery {
                query: Some("private-data".into()),
                ..query()
            }
        )?["entries"],
        json!([])
    );
    assert!(read(
        &store,
        LedgerQuery {
            task_id: Some("secret".into()),
            ..query()
        }
    )
    .is_err());
    let item = &page["entries"][2];
    for word in ["ALBUMS", "Photo order", "2026-12-02", "explorer"] {
        let hits = read(
            &store,
            LedgerQuery {
                query: Some(word.into()),
                ..query()
            },
        )?;
        assert!(
            hits["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["id"] == item["id"]),
            "{word}"
        );
    }
    let mut correction = Correction {
        kind: "ledger_correction".into(),
        operation_id: uuid::Uuid::new_v4().to_string(),
        project_id: "q".into(),
        entry_id: item["id"].as_str().unwrap().to_owned(),
        text: "Only after restart".into(),
    };
    assert!(correct(&store, &correction).is_err());
    correction.project_id = "p".into();
    let receipt = correct(&store, &correction)?;
    assert_eq!(correct(&store, &correction)?, receipt);
    correction.text = "Changed on replay".into();
    assert!(correct(&store, &correction).is_err());
    let connection = store.lock()?;
    connection.execute(
        "UPDATE tasks SET description=?1 WHERE id='later'",
        [format!("[Project ledger {}]", correction.entry_id)],
    )?;
    let projection = role_projection(&connection, "p", "later", "later", true)?.unwrap();
    assert_eq!(
        projection["cited"]["superseded_by"],
        receipt["result"]["id"]
    );
    assert_eq!(projection["recent"][0]["text"], "Only after restart");
    assert_eq!(projection["latest"], 4);
    assert!(role_projection(&connection, "q", "later", "later", true)?.is_none());
    let cursor = crate::task_cli::RoleContextCursor::parse(&format!(
        "v1:ledger:0:{}:{}:Albums",
        "a".repeat(32),
        "b".repeat(32)
    ))?;
    let payload = json!({"project_ledger":projection});
    assert_eq!(
        role_search(&connection, "p", &payload, &cursor)?["entry"]["id"],
        item["id"]
    );
    assert!(role_search(&connection, "p", &json!({}), &cursor).is_err());
    assert!(connection
        .execute("UPDATE project_ledger SET correction='tampered'", [])
        .is_err());
    assert!(connection
        .execute("DELETE FROM project_ledger", [])
        .is_err());
    connection.execute(
        "UPDATE attempts SET status='capability_validation' WHERE id='later'",
        [],
    )?;
    assert!(role_projection(&connection, "p", "later", "later", true)?.is_none());
    Ok(())
}

#[test]
fn cited_assessment_and_latest_correction_survive_the_recent_window() -> Result<()> {
    let store = fixture()?;
    let id: String = store.lock()?.query_row(
        "SELECT id FROM project_ledger WHERE project_id='p' AND source_id='a'",
        [],
        |r| r.get(0),
    )?;
    let mut latest = id.clone();
    for text in ["After restart", "After changing the default"] {
        let receipt = correct(
            &store,
            &Correction {
                kind: "ledger_correction".into(),
                operation_id: uuid::Uuid::new_v4().to_string(),
                project_id: "p".into(),
                entry_id: latest,
                text: text.into(),
            },
        )?;
        latest = receipt["result"]["id"].as_str().unwrap().to_owned();
    }
    let connection = store.lock()?;
    connection.execute(
        "UPDATE tasks SET description=?1 WHERE id IN ('later','secret')",
        [format!("[Project ledger {id}]")],
    )?;
    connection.execute_batch(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
         SELECT 'more-'||id,'more-'||id,'codex','codex','complete','Newer report','[]','{}','now'
         FROM role_results WHERE id IN ('a','c','d')",
    )?;
    for paged in [false, true] {
        let ledger = role_projection(&connection, "p", "later", "later", paged)?.unwrap();
        assert_eq!(ledger["recent"].as_array().unwrap().len(), 3);
        assert!(!ledger["recent"].to_string().contains(&latest));
        assert_eq!(ledger["cited"]["provider"], "codex");
        assert_eq!(ledger["cited"]["text"], "Sort is stable");
        assert_eq!(ledger["latest_correction"]["id"], latest);
        assert_eq!(
            ledger["latest_correction"]["text"],
            "After changing the default"
        );
    }
    let other = role_projection(&connection, "q", "secret", "secret", false)?.unwrap();
    assert_eq!(other["cited"]["withheld"], true);
    assert!(other.get("latest_correction").is_none());

    let cursor = crate::task_cli::RoleContextCursor::parse(&format!(
        "v1:ledger:0:{}:{}:{}",
        "a".repeat(32),
        "b".repeat(32),
        id.to_ascii_uppercase()
    ))?;
    let ledger = role_projection(&connection, "p", "later", "later", true)?;
    let hit = role_search(&connection, "p", &json!({"project_ledger":ledger}), &cursor)?;
    assert_eq!(hit["entry"]["id"], id);
    assert!(hit["next"].is_null());
    let miss = role_search(&connection, "q", &json!({"project_ledger":other}), &cursor)?;
    assert!(miss["entry"].is_null());
    Ok(())
}

#[test]
fn upgrade_indexes_only_published_sources_and_preserves_project_order() -> Result<()> {
    let store = fixture()?;
    let connection = store.lock()?;
    connection.execute_batch(
        "DROP TRIGGER ledger_assessment; DROP TRIGGER ledger_check; DROP TRIGGER ledger_knowledge; DROP TRIGGER ledger_decision;
         DROP TABLE project_ledger;
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
          VALUES('event','approve','human','human.command.applied','task','t','{\"state\":\"plan_approved\",\"reason\":\"never share\"}','2026-12-04T11:00:00Z');
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
          VALUES('private','hook','hook','provider.hook.received','task','t','{}','2026-12-05T11:00:00Z');")?;
    connection.execute_batch(include_str!("../../migrations/054_project_ledger.sql"))?;
    let (items, next) = search(&connection, &query(), 1)?;
    assert_eq!(items[0]["sequence"], 4);
    assert_eq!(items[0]["text"], "plan_approved");
    assert!(!items[0].to_string().contains("never share"));
    assert_eq!(next, Some(4));
    let (more, _) = search(
        &connection,
        &LedgerQuery {
            before: next,
            ..query()
        },
        ENTRY_LIMIT,
    )?;
    assert_eq!(more.len(), 3);
    Ok(())
}
