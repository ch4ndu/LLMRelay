use super::access::Feature;
use super::companion::Call;
use super::summary;
use super::transport::Failure;
use crate::domain::HumanCommand;
use crate::workflow::{self, mobile::Marker};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[cfg(test)]
#[path = "delegation_tests.rs"]
mod delegation_tests;
#[path = "supervision.rs"]
mod supervision;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Cadence {
    Daily,
    Weekly,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Template {
    recipe: String,
    revision: String,
    version: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Request {
    Configurations {
        offset: u32,
    },
    Recipes {
        offset: u32,
    },
    Schedules {
        offset: u32,
    },
    Inspect {},
    Create {
        template: Template,
    },
    Update {
        title: String,
        description: String,
    },
    Start {
        scope: String,
    },
    Schedule {
        template: Template,
        name: String,
        cadence: Cadence,
        anchor: i64,
    },
    SetSchedule {
        schedule: String,
        version: i64,
        paused: bool,
    },
    SetQueue {
        paused: bool,
        impact: String,
    },
    Pause {
        attempt: String,
    },
    Resume {
        attempt: String,
    },
    Resolve {
        attempt: String,
        recovery: String,
        session: String,
    },
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    use Feature::{Control, Draft, Schedule, Start};
    match (call.feature, call.target.task(), request) {
        (Draft, None, Request::Configurations { offset }) => {
            call.read(|db, _, _| configurations(db, call.project, offset))
        }
        (Draft | Schedule, None, Request::Recipes { offset }) => {
            call.read(|db, _, _| recipes(db, call.project, offset))
        }
        (Schedule, None, Request::Schedules { offset }) => {
            call.read(|db, _, _| schedules(db, call.project, offset))
        }
        (Draft, Some(task), Request::Inspect {}) => {
            call.read(|db, _, version| inspect(db, call, task, version))
        }
        (Start, Some(task), Request::Inspect {}) => inspect_start(call, task),
        (Draft, None, Request::Create { template }) => {
            let command = HumanCommand::CreateDraftFromRecipe {
                operation_id: call.write()?.id.clone(),
                project_id: call.project.into(),
                recipe_id: template.recipe.clone(),
                recipe_revision_id: template.revision.clone(),
                expected_recipe_version: template.version,
            };
            call.command(command, |tx| template.verify(tx, call.project))
        }
        (Draft, Some(task), Request::Update { title, description }) => {
            update(call, task, title, description)
        }
        (Start, Some(task), Request::Start { scope }) => {
            let intent = call.write()?;
            let command = HumanCommand::StartTask {
                operation_id: intent.id.clone(),
                task_id: task.into(),
                expected_version: intent.version,
            };
            call.command(command, |tx| {
                ensure!(start_text_visible(tx, task)?, Failure::Replaced);
                Ok(Marker::Start {
                    scope_hash: scope.clone(),
                })
            })
        }
        (
            Schedule,
            None,
            Request::Schedule {
                template,
                name,
                cadence,
                anchor,
            },
        ) => {
            ensure!(
                safe_title(&name) && name.chars().count() <= 100,
                Failure::Invalid
            );
            let instant = DateTime::<Utc>::from_timestamp_millis(anchor)
                .filter(|_| (0..=253402300799000).contains(&anchor) && anchor % 1000 == 0)
                .context(Failure::Invalid)?;
            let command = HumanCommand::UpsertRecipeSchedule {
                operation_id: call.write()?.id.clone(),
                project_id: call.project.into(),
                schedule_id: None,
                expected_version: None,
                name,
                recipe_revision_id: template.revision.clone(),
                cadence: match cadence {
                    Cadence::Daily => "daily",
                    Cadence::Weekly => "weekly",
                }
                .into(),
                anchor_utc: instant.to_rfc3339_opts(SecondsFormat::Secs, true),
            };
            call.command(command, |tx| template.verify(tx, call.project))
        }
        (
            Schedule,
            None,
            Request::SetSchedule {
                schedule,
                version,
                paused,
            },
        ) => {
            ensure!(summary::id(&schedule) && version > 0, Failure::Invalid);
            let operation_id = call.write()?.id.clone();
            let project_id = call.project.into();
            let command = if paused {
                HumanCommand::PauseRecipeSchedule {
                    operation_id,
                    project_id,
                    schedule_id: schedule.clone(),
                    expected_version: version,
                }
            } else {
                HumanCommand::ResumeRecipeSchedule {
                    operation_id,
                    project_id,
                    schedule_id: schedule.clone(),
                    expected_version: version,
                }
            };
            call.command(command, |tx| {
                ensure!(tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM recipe_schedules s
                     JOIN task_recipe_revisions rr ON rr.id=s.recipe_revision_id
                     JOIN task_recipes r ON r.id=rr.recipe_id AND r.project_id=s.project_id
                     WHERE s.id=?1 AND s.project_id=?2 AND s.paused<>?3 AND rr.preset='single_agent')",
                    params![schedule,call.project,paused], |r| r.get::<_,bool>(0))?, Failure::Replaced);
                Ok(Marker::Checked)
            })
        }
        (Control, _, action) => supervision::handle(call, action),
        _ => Err(Failure::Invalid.into()),
    }
}

impl Template {
    fn verify(&self, db: &Connection, project: &str) -> Result<Marker> {
        ensure!(
            summary::id(&self.recipe) && summary::id(&self.revision) && self.version > 0,
            Failure::Invalid
        );
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_recipes r JOIN task_recipe_revisions rr
               ON rr.recipe_id=r.id AND rr.revision=r.current_revision
             WHERE r.project_id=?1 AND r.id=?2 AND rr.id=?3 AND r.version=?4
               AND r.archived_at IS NULL AND rr.preset='single_agent')",
                params![project, self.recipe, self.revision, self.version],
                |r| r.get::<_, bool>(0)
            )?,
            Failure::Replaced
        );
        Ok(Marker::Checked)
    }
}

fn safe_title(value: &str) -> bool {
    value == value.trim() && value != "Title hidden" && summary::title(value.into()) == value
}

fn safe_description(value: &str) -> bool {
    value.is_empty() || (summary::text(value) && !summary::private(value))
}

fn visible_criteria(raw: Option<String>) -> Result<Option<Vec<String>>> {
    Ok(raw
        .map(|raw| serde_json::from_str::<Vec<String>>(&raw))
        .transpose()?
        .filter(|items| items.len() <= 32 && items.iter().all(|s| safe_description(s))))
}

// A matching host scope alone does not prove the phone could display the request.
fn start_text_visible(db: &Connection, task: &str) -> Result<bool> {
    let text: Option<(String, String, String)> = db
        .query_row(
            "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1
           AND length(CAST(title AS BLOB))<=512 AND length(CAST(description AS BLOB))<=8192
           AND length(CAST(acceptance_criteria_json AS BLOB))<=65536",
            [task],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((title, description, criteria)) = text else {
        return Ok(false);
    };
    Ok(safe_title(&title)
        && safe_description(&description)
        && visible_criteria(Some(criteria))?.is_some())
}

fn present(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

fn update(call: &Call<'_>, task: &str, title: String, description: String) -> Result<Value> {
    ensure!(
        safe_title(&title) && title.chars().count() <= 200 && safe_description(&description),
        Failure::Invalid
    );
    let intent = call.write()?;
    // UpdateTask replaces the full record. Never accept ordering, team or criteria from the phone.
    let (criteria, priority, manual_order): (String, i64, i64) = {
        let db = call.app.store.lock()?;
        let _grant = intent.admit(call.app, call.scope, &db)?;
        db.query_row(
            "SELECT acceptance_criteria_json,priority,manual_order FROM tasks WHERE id=?1
            AND lifecycle='backlog' AND length(CAST(acceptance_criteria_json AS BLOB))<=262144",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context(Failure::Blocked)?
    };
    let command = HumanCommand::UpdateTask {
        operation_id: intent.id.clone(),
        task_id: task.into(),
        expected_version: intent.version,
        title,
        description,
        acceptance_criteria: serde_json::from_str(&criteria)?,
        priority,
        manual_order,
        role_overrides: Value::Null,
    };
    call.command(command, |tx| {
        ensure!(
            inspect(tx, call, task, intent.version)?["editable"] == true,
            Failure::Blocked
        );
        Ok(Marker::Checked)
    })
}

fn capacity(db: &Connection, project: &str) -> Result<Value> {
    let controls = crate::scheduler::run_controls::load(db, project)?;
    let active: i64 = db.query_row(&format!(
        "SELECT count(*) {} AND EXISTS(SELECT 1 FROM claims c WHERE c.task_id=t.id
            AND c.attempt_id=a.id AND c.state IN ('reserved','launching','running','unknown','stopping'))",
        summary::TASKS), params![json!([project]).to_string(),Option::<String>::None], |r| r.get(0))?;
    let (title, paused): (String, bool) = db.query_row(
        "SELECT display_name,queue_paused FROM projects WHERE id=?1",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(
        json!({"project":summary::title(title),"paused":paused,"active":active,
        "limit":if controls.settings.enabled {controls.settings.concurrency_limit} else {2},
        "automaticHeld":controls.stop_reason.is_some(),"checksHeld":controls.settings.enabled && controls.settings.hold_checks}),
    )
}

fn agent(role: String, provider: String, model: String, effort: String) -> Value {
    json!({"role":summary::title(role),"provider":summary::title(provider),
        "model":summary::title(model),"effort":summary::title(effort)})
}

fn profiles(
    db: &Connection,
    project: &str,
    writer: &str,
    reviewer: Option<&str>,
) -> Result<Vec<Value>> {
    let mut team = Vec::new();
    for (role, id) in [("Writer", Some(writer)), ("Reviewer", reviewer)] {
        if let Some(id) = id {
            let member = db
                .query_row(
                    "SELECT r.provider,r.model,r.effort FROM agent_profile_revisions r
                 JOIN agent_profiles p ON p.id=r.profile_id WHERE p.project_id=?1 AND r.id=?2",
                    params![project, id],
                    |r| Ok(agent(role.into(), r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .context(Failure::Blocked)?;
            team.push(member);
        }
    }
    Ok(team)
}

fn trip_team(
    db: &Connection,
    task: Option<&str>,
    profile: Option<&str>,
    project: &str,
) -> Result<Vec<Value>> {
    let mut statement = db.prepare(
        "WITH members(role,config) AS (
           SELECT role,config_json FROM role_settings rs WHERE task_id=?1 AND revision=(
             SELECT max(revision) FROM role_settings WHERE task_id=rs.task_id AND role=rs.role)
           UNION ALL
           SELECT j.key,j.value FROM project_profile_set_revisions pr
             JOIN project_profile_sets p ON p.id=pr.profile_set_id JOIN json_each(pr.roles_json) j
             WHERE pr.id=?2 AND p.project_id=?3)
         SELECT role,json_extract(config,'$.provider'),json_extract(config,'$.model'),
           json_extract(config,'$.effort') FROM members ORDER BY role LIMIT 7",
    )?;
    let team = statement
        .query_map(params![task, profile, project], |r| {
            Ok(agent(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(team.len() <= 6, Failure::Blocked);
    Ok(team)
}

fn configurations(db: &Connection, project: &str, offset: u32) -> Result<Value> {
    let mut query = db.prepare(
        "SELECT 'trip' AS family,p.name AS name,pr.id AS profile,pr.revision AS revision,c.revision AS config
         FROM project_profile_sets p JOIN project_profile_set_revisions pr
           ON pr.profile_set_id=p.id AND pr.revision=p.current_revision
         JOIN trip_config_revisions c ON c.id=pr.config_revision_id AND c.project_id=p.project_id
         WHERE p.project_id=?1 AND p.archived_at IS NULL
         UNION
         SELECT 'single_agent',p.display_name,pr.id,pr.revision,c.revision
         FROM agent_profiles p JOIN agent_profile_revisions pr ON pr.profile_id=p.id
           AND pr.id=p.current_revision_id AND pr.purpose='workspace_writer'
         LEFT JOIN profile_admissions a ON a.project_id=p.project_id AND a.profile_revision_id=pr.id
           AND a.state='activated'
         LEFT JOIN execution_config_revisions c ON c.id=a.execution_config_revision_id AND c.project_id=p.project_id
         WHERE p.project_id=?1
         ORDER BY name,profile,config LIMIT 9 OFFSET ?2")?;
    let mut rows = query.query(params![project, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let family: String = row.get(0)?;
        let profile: String = row.get(2)?;
        ensure!(summary::id(&profile), Failure::Blocked);
        let team = if family == "trip" {
            trip_team(db, None, Some(&profile), project)?
        } else {
            profiles(db, project, &profile, None)?
        };
        items.push(present(json!({"family":family,"name":summary::title(row.get(1)?),
            "profile":profile,"revision":row.get::<_,i64>(3)?,"configuration":row.get::<_,Option<i64>>(4)?,
            "team":team})));
    }
    let more = items.len() > 8;
    items.truncate(8);
    Ok(json!({"capacity":capacity(db,project)?,"configurations":items,"more":more}))
}

fn recipes(db: &Connection, project: &str, offset: u32) -> Result<Value> {
    let mut query = db.prepare(
        "SELECT r.id,rr.id,r.version,r.name,rr.revision,rr.title,rr.family,
            COALESCE(tc.revision,ec.revision),rr.profile_revision_id,rr.primary_profile_revision_id,
            rr.reviewer_profile_revision_id,json_array_length(rr.required_check_ids_json),
            rr.workflow_version,ps.name,pr.revision
         FROM task_recipes r JOIN task_recipe_revisions rr ON rr.recipe_id=r.id AND rr.revision=r.current_revision
         LEFT JOIN trip_config_revisions tc ON tc.id=rr.config_revision_id AND tc.project_id=r.project_id
         LEFT JOIN execution_config_revisions ec ON ec.id=rr.execution_config_revision_id AND ec.project_id=r.project_id
         LEFT JOIN project_profile_set_revisions pr ON pr.id=rr.profile_revision_id
         LEFT JOIN project_profile_sets ps ON ps.id=pr.profile_set_id AND ps.project_id=r.project_id
         WHERE r.project_id=?1 AND r.archived_at IS NULL AND rr.preset='single_agent'
           AND (rr.family='single_agent' OR (ps.id IS NOT NULL AND ps.archived_at IS NULL))
         ORDER BY r.name,r.id LIMIT 9 OFFSET ?2")?;
    let mut rows = query.query(params![project, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let key = Template {
            recipe: row.get(0)?,
            revision: row.get(1)?,
            version: row.get(2)?,
        };
        ensure!(
            summary::id(&key.recipe) && summary::id(&key.revision),
            Failure::Blocked
        );
        let family: String = row.get(6)?;
        let team = if family == "trip" {
            trip_team(db, None, Some(&row.get::<_, String>(8)?), project)?
        } else {
            profiles(
                db,
                project,
                &row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?.as_deref(),
            )?
        };
        items.push(present(json!({"template":key,"name":summary::title(row.get(3)?),
            "number":row.get::<_,i64>(4)?,"title":summary::title(row.get(5)?),
            "family":family,"configuration":row.get::<_,i64>(7)?,"team":team,
            "checks":row.get::<_,i64>(11)?,"workflow":summary::title(row.get(12)?),
            "profile":row.get::<_,Option<String>>(13)?.map(summary::title),"profileRevision":row.get::<_,Option<i64>>(14)?})));
    }
    let more = items.len() > 8;
    items.truncate(8);
    Ok(json!({"capacity":capacity(db,project)?,"recipes":items,"more":more}))
}

fn schedules(db: &Connection, project: &str, offset: u32) -> Result<Value> {
    let mut query = db.prepare(
        "SELECT s.id,s.version,s.name,s.cadence,s.anchor_utc,s.next_fire_utc,s.paused,r.name,rr.revision
         FROM recipe_schedules s JOIN task_recipe_revisions rr ON rr.id=s.recipe_revision_id
         JOIN task_recipes r ON r.id=rr.recipe_id AND r.project_id=s.project_id
         WHERE s.project_id=?1 AND s.archived_at IS NULL AND s.mode='create_draft'
           AND s.active_authorization_id IS NULL AND rr.preset='single_agent'
         ORDER BY s.name,s.id LIMIT 9 OFFSET ?2")?;
    let mut rows = query.query(params![project, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        ensure!(summary::id(&id), Failure::Blocked);
        items.push(present(json!({"schedule":id,"version":row.get::<_,i64>(1)?,"name":summary::title(row.get(2)?),
            "cadence":row.get::<_,String>(3)?,"anchor":summary::millis(&row.get::<_,String>(4)?)?,
            "next":row.get::<_,Option<String>>(5)?.as_deref().map(summary::millis).transpose()?,
            "paused":row.get::<_,bool>(6)?,"recipe":summary::title(row.get(7)?),"number":row.get::<_,i64>(8)?})));
    }
    let more = items.len() > 8;
    items.truncate(8);
    Ok(json!({"capacity":capacity(db,project)?,"schedules":items,"more":more}))
}

fn inspect_start(call: &Call<'_>, task: &str) -> Result<Value> {
    ensure!(call.intent.is_none(), Failure::Invalid);
    let (versions, preview) = {
        let reader = call.app.store.independent_reader()?;
        let mut db = reader.lock()?;
        let tx = db.transaction()?;
        let versions = super::companion::check_target(
            &tx,
            call.scope,
            call.project,
            call.target,
            call.feature,
        )?;
        (versions, inspect(&tx, call, task, versions.1)?)
    };
    call.read(|db, project_version, version| {
        ensure!(versions == (project_version, version), Failure::Replaced);
        if preview.get("scope").is_some() {
            ensure!(
                call.app.dispatch_enabled() && !workflow::start::restore_held(db)?,
                Failure::Blocked
            );
        }
        Ok(preview)
    })
}

fn inspect(db: &Connection, call: &Call<'_>, task: &str, version: i64) -> Result<Value> {
    let mut statement = db.prepare(
        "SELECT CASE WHEN length(CAST(t.title AS BLOB))<=512 THEN t.title ELSE 'Title hidden' END,
            CASE WHEN length(CAST(t.description AS BLOB))<=8192 THEN t.description END,t.lifecycle,
            COALESCE(s.family,'trip'),s.profile_revision_id,s.reviewer_profile_revision_id,
            COALESCE(tc.revision,ec.revision),COALESCE(s.allow_parallel,0),
            EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id),
            EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id),
            json_array_length(t.acceptance_criteria_json),CASE WHEN r.id IS NOT NULL THEN rr.revision END,r.name,
            CASE WHEN s.family='single_agent' THEN json_array_length(s.check_ids_json)
              ELSE (SELECT count(*) FROM trip_verification_checks c WHERE c.project_id=t.project_id
                AND c.config_revision_id=ps.active_config_revision_id AND c.enabled=1) END,
            CASE WHEN length(CAST(t.acceptance_criteria_json AS BLOB))<=65536 THEN t.acceptance_criteria_json END
         FROM tasks t LEFT JOIN task_workflow_selections s ON s.task_id=t.id
         LEFT JOIN trip_project_state ps ON ps.project_id=t.project_id
         LEFT JOIN trip_config_revisions tc ON tc.id=ps.active_config_revision_id AND tc.project_id=t.project_id
            AND COALESCE(s.family,'trip')='trip'
         LEFT JOIN execution_config_revisions ec ON ec.id=s.execution_config_revision_id AND ec.project_id=t.project_id
         LEFT JOIN task_recipe_bindings b ON b.task_id=t.id AND b.project_id=t.project_id
         LEFT JOIN task_recipe_revisions rr ON rr.id=b.recipe_revision_id
         LEFT JOIN task_recipes r ON r.id=rr.recipe_id AND r.project_id=t.project_id
         WHERE t.id=?1 AND t.project_id=?2")?;
    let mut rows = statement.query(params![task, call.project])?;
    let row = rows.next()?.context(Failure::Replaced)?;
    let title: String = row.get(0)?;
    let description: Option<String> = row.get(1)?;
    let lifecycle: String = row.get(2)?;
    let family: String = row.get(3)?;
    let team = if family == "trip" {
        trip_team(db, Some(task), None, call.project)?
    } else {
        profiles(
            db,
            call.project,
            &row.get::<_, String>(4)?,
            row.get::<_, Option<String>>(5)?.as_deref(),
        )?
    };
    let config: Option<i64> = row.get(6)?;
    let isolated = workflow::task_workspace_mode(db, task)?.is_isolated_worktree();
    let unstarted = !row.get::<_, bool>(8)?
        && (lifecycle == "backlog" || (call.feature == Feature::Start && lifecycle == "ready"));
    let visible =
        unstarted && safe_title(&title) && description.as_deref().is_some_and(safe_description);
    let criteria = visible_criteria(row.get::<_, Option<String>>(14)?.filter(|_| visible))?;
    let editable = call.feature == Feature::Draft && visible && !workflow::start::restore_held(db)?;
    let review = if call.feature == Feature::Start
        && config.is_some()
        && criteria.is_some()
        && team.len() == (if family == "trip" { 6 } else { 1 })
        && call.app.dispatch_enabled()
        && workflow::delegation::can_request_start(
            db,
            call.project,
            task,
            &call.app.store.compatibility_bundles,
        )? {
        match workflow::delegation::review_start(db, task, version) {
            Ok(review) => Some(review).filter(workflow::mobile::visible_start),
            Err(error) => match error.downcast_ref::<rusqlite::Error>() {
                None | Some(rusqlite::Error::QueryReturnedNoRows) => None,
                Some(_) => return Err(error),
            },
        }
    } else {
        None
    };
    let review = review.as_ref();
    Ok(present(
        json!({"capacity":capacity(db,call.project)?,"title":summary::title(title),
        "description":description.filter(|_| visible),"editable":editable,"lifecycle":summary::title(lifecycle),
        "family":family,"team":team,"configuration":config,"parallel":row.get::<_,bool>(7)?,
        "pending":row.get::<_,bool>(9)?,"criteria":row.get::<_,i64>(10)?,"finish":criteria,
        "number":row.get::<_,Option<i64>>(11)?,"recipe":row.get::<_,Option<String>>(12)?.map(summary::title),
        "checks":row.get::<_,i64>(13)?,"isolated":isolated,
        "scope":review.map(|r| &r.scope),"startingBranch":review.map(|r| &r.starting_branch),
        "startingCommit":review.map(|r| &r.starting_commit),"taskBranch":review.map(|r| &r.task_branch)}),
    ))
}
