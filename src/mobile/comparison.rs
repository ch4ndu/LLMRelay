use super::*;
use crate::snapshot::comparison::{read, View};

#[derive(Serialize, PartialEq)]
pub(super) struct Publication {
    pub attempt: String,
    pub publication: String,
    pub snapshot: String,
    hash: String,
    baseline: String,
    base_hash: Option<String>,
    prior_binding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_freeze: Option<String>,
    pub active: bool,
}

impl Publication {
    pub fn revision(&self, prior: &str) -> Result<String> {
        json_hash(&(self, prior))
    }
}

// A repeated freeze may reuse both the manifest and snapshot row.
fn current(db: &Connection, task: &str, prior: &str) -> Result<Option<Publication>> {
    ensure!(
        prior.is_empty() || uuid::Uuid::parse_str(prior).is_ok(),
        Failure::Invalid
    );
    // The old side of a deletion can contain selected local edits. Main also has a baseline.
    ensure!(
        crate::workspace::reservation::input(db, task)?.is_none(),
        Failure::Blocked
    );
    if latest(db, task)?.is_none() {
        return Ok(None);
    }
    // TRIP may copy a sealed candidate into a different accepted snapshot.
    // Single agent accepts the candidate itself. Neither changes the original base.
    let sql = "WITH source AS (
            SELECT a.*,COALESCE(b.family,'trip') family
            FROM attempts a LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id
            WHERE a.task_id=?1 ORDER BY a.created_at DESC,a.rowid DESC LIMIT 1
         )
         SELECT a.id,CASE WHEN a.family='single_agent' THEN r.id ELSE f.id END,
            s.id,s.manifest_hash,COALESCE(json_extract(w.policy_json,'$.baseline_snapshot_id'),a.base_revision),
            a.candidate_hash IS NOT NULL AND a.status!='needs_recovery'
              AND (a.family!='single_agent' OR r.state!='review_changes_requested')
              AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE state='attention_required'
                AND (attempt_id=a.id OR id='database-restore-hold')),
            (SELECT base.manifest_hash FROM snapshots base JOIN attempts owner ON owner.id=base.attempt_id
                WHERE base.id=json_extract(w.policy_json,'$.baseline_snapshot_id') AND owner.task_id=?1
                  AND base.kind='baseline' AND base.complete=1),
            COALESCE(
              (SELECT json_array(cur.freeze_id,cur.parent,prev.freeze_id,prev.attempt_id,b.manifest_hash)
               FROM local_review_rounds cur
               JOIN local_review_rounds prev ON prev.commit_oid=cur.parent AND prev.changed=1
               JOIN task_branch_owners owner ON owner.attempt_id=prev.attempt_id AND owner.task_id=?1
               JOIN freeze_intents pf ON pf.id=prev.freeze_id AND pf.attempt_id=prev.attempt_id
                 AND pf.kind='candidate' AND pf.state='complete' AND pf.result_snapshot_id=prev.snapshot_id
               JOIN snapshots b ON b.id=prev.snapshot_id AND b.attempt_id=prev.attempt_id AND b.complete=1
                 AND b.workspace_id=owner.workspace_id AND b.kind='candidate' AND b.manifest_hash=prev.candidate_hash
                 AND b.workspace_hash=b.manifest_hash AND b.candidate_head=prev.commit_oid AND b.snapshot_base=b.candidate_head
               WHERE cur.attempt_id=a.id AND cur.snapshot_id=c.id AND cur.candidate_hash=c.manifest_hash
                 AND cur.commit_oid=c.candidate_head AND cur.changed=1 AND prev.rowid<cur.rowid AND b.id=?2
               ORDER BY prev.rowid DESC LIMIT 1),
              (SELECT json_array(i.id,i.operation_id,i.new_attempt_id,p.id,b.manifest_hash)
                FROM snapshots b JOIN attempts p ON p.id=b.attempt_id AND p.task_id=?1
                JOIN rework_intents i ON i.snapshot_id=b.id AND i.parent_attempt_id=p.id
                JOIN attempts child ON child.id=i.new_attempt_id AND child.task_id=?1
                WHERE b.id=?2 AND b.complete=1 AND b.manifest_hash=p.candidate_hash
                  AND p.status='reworked' AND i.state='completed' ORDER BY i.rowid DESC LIMIT 1)),
            CASE WHEN a.family='single_agent' AND EXISTS(
                SELECT 1 FROM task_branch_owners WHERE attempt_id=a.id) THEN f.id END
         FROM source a JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
         JOIN freeze_intents f ON f.rowid=(SELECT rowid FROM freeze_intents
            WHERE attempt_id=a.id AND kind='candidate' AND state='complete' ORDER BY rowid DESC LIMIT 1)
         JOIN snapshots c ON c.id=f.result_snapshot_id AND c.attempt_id=a.id AND c.workspace_id=w.id
            AND c.kind='candidate' AND c.complete=1 AND c.workspace_hash=c.manifest_hash
            AND c.original_base=a.base_revision AND c.snapshot_base=c.candidate_head
         LEFT JOIN workflow_result_bindings r ON r.id=(SELECT id FROM workflow_result_bindings
            WHERE attempt_id=a.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
         JOIN snapshots s ON s.attempt_id=a.id AND s.workspace_id=w.id AND s.complete=1
            AND s.id=COALESCE(a.accepted_snapshot_id,c.id) AND s.manifest_hash=c.manifest_hash
            AND s.original_base=c.original_base AND s.candidate_head=c.candidate_head
            AND s.snapshot_base=c.snapshot_base AND s.workspace_hash=s.manifest_hash
         WHERE (a.candidate_hash IS NULL OR a.candidate_hash=s.manifest_hash)
         AND ((a.family='single_agent' AND r.state NOT IN ('superseded','changes_requested')
            AND r.snapshot_id=c.id AND s.id=c.id AND r.role_generation_id=f.source_role_generation_id
            AND r.candidate_hash=s.manifest_hash AND a.candidate_hash=r.candidate_hash
            AND (r.state='accepted')=(a.accepted_snapshot_id IS NOT NULL))
            OR (a.family='trip' AND (a.accepted_snapshot_id IS NULL OR
                (s.kind='accepted' AND s.manifest_hash=a.candidate_hash))))
         AND (NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=a.id)
            OR EXISTS(SELECT 1 FROM sealed_local_candidates sealed
              JOIN local_review_rounds round ON round.freeze_id=f.id AND round.attempt_id=sealed.attempt_id
                AND round.snapshot_id=sealed.snapshot_id AND round.candidate_hash=sealed.candidate_hash
                AND round.commit_oid=c.candidate_head
              WHERE sealed.attempt_id=a.id AND sealed.snapshot_id=c.id AND sealed.candidate_hash=c.manifest_hash))";
    let result = db
        .query_row(sql, [task, prior], |row| {
            Ok(Publication {
                attempt: row.get(0)?,
                publication: row.get(1)?,
                snapshot: row.get(2)?,
                hash: row.get(3)?,
                baseline: row.get(4)?,
                active: row.get(5)?,
                base_hash: row.get(6)?,
                prior_binding: row.get(7)?,
                local_freeze: row.get(8)?,
            })
        })
        .optional()?;
    ensure!(
        prior.is_empty() || result.as_ref().is_some_and(|p| p.prior_binding.is_some()),
        Failure::Replaced
    );
    Ok(result)
}

fn compare(
    call: &Call<'_>,
    task: &str,
    source: &Publication,
    prior: &str,
    index: Option<u32>,
) -> Result<Value> {
    let view = if prior.is_empty() {
        View::Comparison
    } else {
        ensure!(
            summary::id(prior) && !prior.contains(['/', '\\']),
            Failure::Invalid
        );
        View::SinceReview(prior.into())
    };
    let request = serde_json::from_value(json!({"task_id":task,"attempt_id":source.attempt,
        "snapshot_id":source.snapshot,"candidate_hash":source.hash,"index":index}))?;
    read(&call.app.store, &call.app.paths.artifacts, request, view)
        .map_err(|_| Failure::Replaced.into())
}

fn path(entry: &Value) -> Option<&str> {
    entry["path"].as_str().filter(|p| {
        visible_path(p)
            && !["before_mode", "after_mode"]
                .iter()
                .any(|k| entry[k].as_u64() == Some(0o120000))
    })
}

pub(super) fn files(
    call: &Call<'_>,
    task: &str,
    revision: &str,
    prior: &str,
    search: &str,
    offset: u32,
) -> Result<Value> {
    ensure!(
        call.intent.is_none()
            && search.len() <= 256
            && !search.chars().any(char::is_control)
            && (!revision.is_empty() || offset == 0),
        Failure::Invalid
    );
    let Some(source) = select(call, |db| current(db, task, prior))? else {
        return call.read(|_, _, _| Ok(json!({"notice":"missing"})));
    };
    let expected = source.revision(prior)?;
    ensure!(
        revision.is_empty() || expected == revision,
        Failure::Replaced
    );
    let comparison = compare(call, task, &source, prior, None);
    let search = search.to_lowercase();
    let mut items = Vec::new();
    let mut hidden = false;
    if let Ok(saved) = &comparison {
        let entries = saved["files"].as_array().context(Failure::Blocked)?;
        let mut matched = 0;
        for entry in entries {
            let Some(name) = path(entry) else {
                hidden = true;
                continue;
            };
            if !name.to_lowercase().contains(&search) {
                continue;
            }
            matched += 1;
            if matched <= offset {
                continue;
            }
            items.push(
                json!({"name":name,"status":entry["status"],"preview":entry["preview_kind"],
                "bytes":entry["after_bytes"],"before":entry["before_bytes"],"setup":entry["setup"],
                "permissions":entry["before_mode"].as_u64().zip(entry["after_mode"].as_u64())
                    .is_some_and(|(a,b)|a&0o777!=b&0o777),
                "file":FileRef { revision:expected.clone(),prior:prior.into(),
                    index:u32::try_from(entry["index"].as_u64().context(Failure::Blocked)?)?,
                    id:json_hash(&(&expected,entry))? }}),
            );
            if items.len() > PAGE {
                break;
            }
        }
    }
    call.read(|db, _, _| {
        ensure!(
            current(db, task, prior)?.as_ref() == Some(&source),
            Failure::Replaced
        );
        let Ok(saved) = comparison else {
            return Ok(json!({"notice":"unavailable"}));
        };
        let mut data = page(items, offset);
        data["revision"] = json!(expected);
        data["prior"] = json!(prior);
        data["previous"] = saved["review_snapshot_id"].clone();
        data["hidden"] = json!(hidden);
        data["stale"] = json!(!source.active);
        Ok(data)
    })
}

pub(super) struct Detail {
    pub source: Publication,
    pub name: String,
    prior: String,
    rows: Vec<Row>,
    preview: String,
}

#[derive(Serialize)]
struct Row {
    hunk: String,
    old: Option<u64>,
    new: Option<u64>,
    left: Option<String>,
    right: Option<String>,
    changed: bool,
}

impl Detail {
    pub fn verify(&self, db: &Connection, task: &str) -> Result<()> {
        ensure!(
            current(db, task, &self.prior)?.as_ref() == Some(&self.source),
            Failure::Replaced
        );
        Ok(())
    }

    pub fn validate(&self, range: &LineRange) -> Result<()> {
        ensure!(
            self.source.active
                && range.first > 0
                && range.last >= range.first
                && range.last - range.first < 100,
            Failure::Invalid
        );
        let count = self
            .rows
            .iter()
            .filter(|row| {
                let (number, text) = match range.side {
                    LineSide::Old => (row.old, &row.left),
                    LineSide::New => (row.new, &row.right),
                };
                row.hunk == range.hunk
                    && number.is_some_and(|n| (range.first..=range.last).contains(&n))
                    && text.as_deref().is_some_and(|s| s != HIDDEN)
            })
            .count();
        ensure!(
            count as u64 == range.last - range.first + 1,
            Failure::Replaced
        );
        Ok(())
    }
}

pub(super) fn detail(call: &Call<'_>, task: &str, file: &FileRef) -> Result<Detail> {
    let source = select(call, |db| current(db, task, &file.prior))?.context(Failure::Replaced)?;
    ensure!(
        source.revision(&file.prior)? == file.revision,
        Failure::Replaced
    );
    let saved = compare(call, task, &source, &file.prior, Some(file.index))?;
    let entry = &saved["file"];
    ensure!(
        json_hash(&(&file.revision, entry))? == file.id,
        Failure::Replaced
    );
    let name = path(entry).context(Failure::Blocked)?.to_owned();
    let mut preview = entry["preview_kind"]
        .as_str()
        .context(Failure::Blocked)?
        .to_owned();
    let mut rows = vec![];
    if preview == "text" {
        let content = &saved["content"];
        let before = content["before"].as_str().context(Failure::Blocked)?;
        let after = content["after"].as_str().context(Failure::Blocked)?;
        if matches!(
            name.to_ascii_lowercase().rsplit('.').next(),
            Some("htm" | "html" | "xhtml")
        ) || [before, after]
            .iter()
            .any(|s| s.to_ascii_lowercase().contains("private key"))
        {
            preview = "restricted".into();
        } else {
            rows = layout(before, after);
        }
    }
    Ok(Detail {
        source,
        name,
        prior: file.prior.clone(),
        rows,
        preview,
    })
}

// Only align the two saved previews for display. Bounded lookahead keeps
// repeated lines linear. Beyond the window show the whole replacement.
fn layout(before: &str, after: &str) -> Vec<Row> {
    let old: Vec<_> = before.split_inclusive('\n').collect();
    let new: Vec<_> = after.split_inclusive('\n').collect();
    let (mut i, mut j) = (0, 0);
    let mut rows = Vec::new();
    let mut group = 0;
    let mut context = 0;
    while i < old.len() || j < new.len() {
        let equal = old.get(i) == new.get(j);
        if !equal && (group == 0 || context > 6) {
            group += 1;
        }
        context = if equal { context + 1 } else { 0 };
        let (mut left, mut right) = (i < old.len(), j < new.len());
        if left && right && !equal {
            for n in 1..=24 {
                if old.get(i + n) == new.get(j) {
                    right = false;
                    break;
                }
                if new.get(j + n) == old.get(i) {
                    left = false;
                    break;
                }
                if old.get(i + n).is_some() && old.get(i + n) == new.get(j + n) {
                    break;
                }
            }
        }
        let display = |s: &str| {
            let mut text = plain(s.trim_end_matches('\n'));
            if !s.ends_with('\n') && text != HIDDEN {
                text.push_str(" ⟨no final newline⟩");
            }
            text
        };
        rows.push(Row {
            hunk: group.max(1).to_string(),
            old: left.then_some(i as u64 + 1),
            new: right.then_some(j as u64 + 1),
            left: left.then(|| display(old[i])),
            right: right.then(|| display(new[j])),
            changed: !equal,
        });
        i += usize::from(left);
        j += usize::from(right);
    }
    rows
}

pub(super) fn lines(call: &Call<'_>, task: &str, file: &FileRef, offset: u32) -> Result<Value> {
    ensure!(call.intent.is_none(), Failure::Invalid);
    let detail = detail(call, task, file)?;
    let start = offset as usize;
    ensure!(start <= detail.rows.len(), Failure::Invalid);
    let end = (start + PAGE).min(detail.rows.len());
    let previous = detail.rows[..start].iter().rposition(|r| r.changed);
    let next = detail.rows[end..]
        .iter()
        .position(|r| r.changed)
        .map(|i| i + end);
    call.read(|db, _, _| {
        detail.verify(db, task)?;
        Ok(
            json!({"name":detail.name,"preview":detail.preview,"lines":&detail.rows[start..end],
            "offset":start,"more":end<detail.rows.len(),"total":detail.rows.len(),
            "previousChange":previous,"nextChange":next,"stale":!detail.source.active}),
        )
    })
}
