use super::*;
use anyhow::ensure;
use std::time::{Duration as Elapsed, Instant};

const STALE: &str = "Decision context changed. Request fresh context.";

pub(super) struct Observation {
    scope: KnowledgeRepositoryScope,
    started: Instant,
    head: Option<String>,
}

impl Observation {
    pub(super) fn observe(scope: KnowledgeRepositoryScope) -> Self {
        let started = Instant::now();
        let head = inspect(&scope).ok().map(|repository| repository.head);
        Self {
            scope,
            started,
            head,
        }
    }

    pub(super) fn head(&self) -> Option<&str> {
        self.head.as_deref().filter(|_| self.fresh())
    }

    fn fresh(&self) -> bool {
        self.started.elapsed() <= Elapsed::from_secs(1)
    }
}

#[derive(PartialEq)]
struct Current {
    input: DecisionInput,
    invocation: String,
    task_version: i64,
    manifest_hash: String,
    block: String,
    decisions: Vec<usize>,
    expires: Option<DateTime<Utc>>,
}

/// What a supported read proved about the attempt's decision selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionInput {
    Unknown,
    Unmarked,
    Excluded,
    Marked,
}

pub(crate) struct Projection {
    observation: Option<Observation>,
    attempt: String,
    current: Current,
}

pub(crate) struct Frame {
    pub projection: Projection,
    pub transport: Option<receipts::Transport>,
    pub request_id: String,
    pub result_hash: String,
}

fn role_input(role: &str) -> Result<DecisionInput> {
    if RECIPIENTS.contains(&role) {
        return Ok(DecisionInput::Marked);
    }
    ensure!(role == "code_reviewer", STALE);
    Ok(DecisionInput::Excluded)
}

fn actor_in(db: &Connection, context: &ExecutionContext) -> Result<(String, i64, String)> {
    let ExecutionContext::Trip(bound) = context else {
        bail!(STALE)
    };
    let (actor, task, role) = crate::ledger::reader(context).context(STALE)?;
    ensure!(
        crate::ledger::ordinary_attempt(db, &actor.attempt_id)?
            && !crate::workflow::start::restore_held(db)?,
        STALE
    );
    crate::workflow::require_supported_attempt_execution(db, &actor.attempt_id)?;
    let version = db.query_row(
        "SELECT t.version FROM tasks t JOIN attempts a ON a.task_id=t.id
         JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready' AND w.base_revision=a.base_revision
         JOIN projects p ON p.id=t.project_id AND p.repository_identity=w.repository_identity
         JOIN role_generations g ON g.attempt_id=a.id
         JOIN sessions s ON s.role_generation_id=g.id AND s.provider=g.provider
         JOIN role_credentials rc ON rc.role_generation_id=g.id AND rc.revoked_at IS NULL
         WHERE p.id=?1 AND t.id=?2 AND a.id=?3 AND g.id=?4 AND s.id=?5
           AND s.transcript_epoch=?6 AND g.role=?7 AND g.provider=?8 AND rc.id=?9
           AND t.archived_at IS NULL AND t.lifecycle NOT IN ('done','cancelled')
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND a.status IN ('running','held')
           AND g.status NOT IN ('replaced','revoked','exited','launch_failed','recovery_required','finished')
           AND s.validation_cell IS NULL AND s.setup_permit_id IS NULL
           AND s.status='running' AND s.interrupt_requested_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=a.id
             AND newer.role=g.role AND newer.lane_id=g.lane_id AND newer.generation>g.generation)
           AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json)
             WHERE value='read_context')
           AND a.configuration_revision=?10 AND g.lane_id=?11",
        params![actor.project_id,task,actor.attempt_id,actor.role_generation_id,actor.session_id,
            actor.transcript_epoch,role,actor.provider.to_string(),actor.credential_id,
            bound.configuration_revision,bound.lane_id],
        |row| row.get(0),
    ).optional()?.context(STALE)?;
    ensure!(
        crate::workflow::attempt_family(db, &actor.attempt_id)? == WorkflowFamily::Trip,
        STALE
    );
    let invocation = json_hash(&(
        "decision_invocation_v1",
        actor.project_id,
        task,
        actor.attempt_id,
        actor.role_generation_id,
        actor.session_id,
        actor.transcript_epoch,
        actor.credential_id,
        actor.provider,
        &role,
    ))?;
    Ok((invocation, version, role))
}

fn project_in(
    db: &Connection,
    context: &ExecutionContext,
    manifest: &KnowledgeManifest,
    observation: Option<&Observation>,
) -> Result<Current> {
    let (invocation, task_version, role) = actor_in(db, context)?;
    let input = role_input(&role)?;
    ensure!(
        manifest
            .preview
            .items
            .iter()
            .filter_map(|item| item.decision.as_ref())
            .all(|evidence| evidence.recipients == RECIPIENTS),
        STALE
    );
    if let Some(observed) = observation {
        ensure!(
            project_scope_in(db, &manifest.project_id)? == observed.scope,
            STALE
        );
    }
    let frozen: serde_json::Value = serde_json::from_str(&manifest.preview.block)?;
    let entries = frozen["entries"].as_array().context(STALE)?;
    ensure!(wrapped_block(entries)? == manifest.preview.block, STALE);
    let mut texts = entries.iter();
    let mut included = Vec::new();
    let mut decisions = Vec::new();
    let mut expires = None;
    for (position, item) in manifest.preview.items.iter().enumerate() {
        if item.disposition != KnowledgeDisposition::Included {
            continue;
        }
        let text = texts.next().context(STALE)?;
        ensure!(
            json_hash(text)? == item.text_hash
                && text["entry_id"] == item.selection.entry_id
                && text["revision_id"] == item.selection.revision_id
                && text.get("decision").is_some() == item.decision.is_some(),
            STALE
        );
        if let Some(evidence) = &item.decision {
            if input == DecisionInput::Excluded {
                continue;
            }
            if evidence.verified_commit.is_some()
                && evidence.verified_commit.as_deref() != observation.and_then(Observation::head)
            {
                continue;
            }
            if let Err(error) = frozen_evidence_in(db, manifest, item, evidence) {
                if error.is::<rusqlite::Error>() || error.is::<serde_json::Error>() {
                    return Err(error);
                }
                continue;
            }
            decisions.push(position);
            let deadline = time(&evidence.expires_at)?;
            expires =
                Some(expires.map_or(deadline, |previous: DateTime<Utc>| previous.min(deadline)));
        }
        included.push(text.clone());
    }
    ensure!(texts.next().is_none(), STALE);
    Ok(Current {
        input,
        invocation,
        task_version,
        manifest_hash: json_hash(manifest)?,
        block: wrapped_block(&included)?,
        decisions,
        expires,
    })
}

fn unmarked_input_in(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
    manifest: Option<&KnowledgeManifest>,
) -> Result<DecisionInput> {
    let ordinary = match manifest {
        Some(manifest) => manifest.project_id == project,
        // A selection without its frozen manifest is missing evidence.
        None => {
            let saved: Option<(bool, bool)> = db
                .query_row(
                    "SELECT t.knowledge_selection_json IS NULL,
                       EXISTS(SELECT 1 FROM json_each(t.knowledge_selection_json,'$.request.selection')
                         WHERE json_extract(value,'$.decision') IS NOT NULL)
                     FROM tasks t JOIN attempts a ON a.task_id=t.id
                     WHERE a.id=?1 AND t.id=?2 AND t.project_id=?3",
                    params![attempt, task, project],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (unselected, decisions) = saved.unwrap_or((false, false));
            ensure!(!decisions, STALE);
            unselected
        }
    };
    Ok(if ordinary {
        DecisionInput::Unmarked
    } else {
        DecisionInput::Unknown
    })
}

pub(crate) fn prepare(store: &Store, context: &ExecutionContext) -> Result<Option<Projection>> {
    Ok(prepare_input(store, context)?.1)
}

pub(crate) fn prepare_input(
    store: &Store,
    context: &ExecutionContext,
) -> Result<(DecisionInput, Option<Projection>)> {
    let Some((actor, task, role)) = crate::ledger::reader(context) else {
        return Ok((DecisionInput::Unknown, None));
    };
    let db = store.lock()?;
    let manifest = match attempt_knowledge_manifest_in(&db, &actor.attempt_id)? {
        Some(manifest) if marked(&manifest) => manifest,
        manifest => {
            let input = unmarked_input_in(
                &db,
                &actor.project_id,
                task,
                &actor.attempt_id,
                manifest.as_ref(),
            )?;
            return Ok((input, None));
        }
    };
    ensure!(manifest.project_id == actor.project_id, STALE);
    let input = role_input(&role)?;
    let needs_head = input == DecisionInput::Marked
        && manifest.preview.items.iter().any(|item| {
            item.disposition == KnowledgeDisposition::Included
                && item
                    .decision
                    .as_ref()
                    .is_some_and(|facts| facts.verified_commit.is_some())
        });
    let (db, observation) = if needs_head {
        actor_in(&db, context)?;
        let scope = project_scope_in(&db, &actor.project_id)?;
        drop(db);
        let observed = Observation::observe(scope);
        (store.lock()?, Some(observed))
    } else {
        (db, None)
    };
    let current = project_in(&db, context, &manifest, observation.as_ref())?;
    let projection = Projection {
        observation,
        attempt: actor.attempt_id,
        current,
    };
    projection.check_age()?;
    Ok((input, Some(projection)))
}

impl Projection {
    pub(crate) fn input(&self) -> DecisionInput {
        self.current.input
    }

    pub(crate) fn block_for(&self, attempt: &str) -> Result<Option<String>> {
        ensure!(self.attempt == attempt, STALE);
        Ok((!self.current.block.is_empty()).then(|| self.current.block.clone()))
    }

    pub(crate) fn check_age(&self) -> Result<()> {
        ensure!(
            self.observation.as_ref().is_none_or(Observation::fresh)
                && self
                    .current
                    .expires
                    .is_none_or(|expires| Utc::now() < expires),
            STALE
        );
        Ok(())
    }

    pub(crate) fn validate_in(
        &self,
        db: &Connection,
        context: &ExecutionContext,
    ) -> Result<KnowledgeManifest> {
        self.check_age()?;
        let manifest = attempt_knowledge_manifest_in(db, &self.attempt)?.context(STALE)?;
        ensure!(
            project_in(db, context, &manifest, self.observation.as_ref())? == self.current,
            STALE
        );
        self.check_age()?;
        Ok(manifest)
    }

    pub(crate) fn reserve_in(
        &self,
        tx: &Transaction<'_>,
        context: &ExecutionContext,
        transport: Option<&receipts::Transport>,
        nonce: &str,
        frame_digest: &str,
    ) -> Result<Option<receipts::Pending>> {
        let manifest = self.validate_in(tx, context)?;
        let Some(transport) = transport.filter(|_| !self.current.decisions.is_empty()) else {
            return Ok(None);
        };
        let (actor, task, role) = crate::ledger::reader(context).context(STALE)?;
        let header = receipts::Header {
            invocation: self.current.invocation.clone(),
            role,
            generation: actor.role_generation_id.clone(),
            manifest_id: manifest.id,
            frozen_block_hash: manifest.preview.block_hash,
            block_hash: hash_text(&self.current.block),
            decisions: self.current.decisions.clone(),
            section: transport.section,
            revision: transport.revision.clone(),
            total: transport.total,
        };
        receipts::reserve_in(
            tx,
            &actor,
            task,
            header,
            transport.ordinal,
            nonce,
            frame_digest,
        )
    }
}

#[test]
fn decision_observation_expires_even_when_the_commit_is_unchanged() {
    let observed = Observation {
        scope: KnowledgeRepositoryScope {
            repository_identity: "repo".into(),
            repository_path: "/unavailable".into(),
            registered_revision: "base".into(),
        },
        head: Some("base".into()),
        started: Instant::now() - Elapsed::from_millis(1001),
    };
    assert!(observed.head().is_none());
}
