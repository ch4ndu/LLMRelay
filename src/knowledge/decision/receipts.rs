use super::*;
use anyhow::ensure;
use serde::Deserialize;
use serde_json::Value;

const INVALID: &str = "The decision receipt could not be verified.";
const MAX_PAGES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivery {
    Unverified,
    Partial,
    Unknown,
    LocallyFlushed,
}

#[derive(Serialize)]
struct Group {
    group: String,
    section: Section,
    role: String,
    generation: String,
    revision: String,
    block_hash: String,
    positions: Vec<usize>,
    total: usize,
    reserved: usize,
    confirmed: usize,
    updated_at: String,
    delivery: Delivery,
}

#[derive(Serialize)]
pub(super) struct Page {
    items: Vec<Group>,
    next: Option<String>,
    pub partial: bool,
    pub delivery: Delivery,
}

impl Page {
    pub(super) fn for_item(&self, position: usize, disposition: KnowledgeDisposition) -> Delivery {
        if disposition == KnowledgeDisposition::OmittedByteLimit {
            return Delivery::Unverified;
        }
        if self.next.is_some() {
            return Delivery::Partial;
        }
        self.items
            .iter()
            .find(|group| group.positions.contains(&position))
            .map_or(Delivery::Unverified, |group| group.delivery)
    }
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    Direct,
    Task,
}

pub(crate) struct Transport {
    pub section: Section,
    pub revision: String,
    pub ordinal: usize,
    pub total: usize,
}

impl Transport {
    pub(crate) fn from_result(
        result: &Value,
        direct_revision: Option<String>,
    ) -> Result<Option<Self>> {
        if let Some(revision) = direct_revision {
            return Ok(Some(Self {
                section: Section::Direct,
                revision,
                ordinal: 0,
                total: 1,
            }));
        }
        if result["section"] != "task" {
            return Ok(None);
        }
        let ordinal = result["page"].as_u64().context(INVALID)? as usize;
        let total = result["pages"].as_u64().context(INVALID)? as usize;
        ensure!(ordinal < total && total <= MAX_PAGES, INVALID);
        Ok(Some(Self {
            section: Section::Task,
            revision: result["revision"].as_str().context(INVALID)?.into(),
            ordinal,
            total,
        }))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Header {
    pub invocation: String,
    pub role: String,
    pub generation: String,
    pub manifest_id: String,
    pub frozen_block_hash: String,
    pub block_hash: String,
    pub decisions: Vec<usize>,
    pub section: Section,
    pub revision: String,
    pub total: usize,
}

impl Header {
    fn group(&self) -> Result<String> {
        json_hash(&(
            "decision_group_v1",
            &self.invocation,
            &self.revision,
            self.section,
        ))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Record {
    DecisionResponse {
        version: u8,
        header: Header,
    },
    Reserved {
        version: u8,
        header_hash: String,
        nonce: String,
        frame: String,
    },
    Confirmed {
        version: u8,
        reservation_hash: String,
    },
}

fn prefix(project: &str, task: &str, attempt: &str) -> Result<String> {
    let scope = json_hash(&("decision_response_v1", project, task, attempt))?;
    Ok(format!("decision:v1:{scope}:"))
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn frame_digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn insert_in(db: &Connection, project: &str, key: &str, record: &Record) -> Result<String> {
    ensure!(key.len() > 128 && key.is_ascii(), INVALID);
    bounded_json(record, 256 * 1024)?;
    let hash = json_hash(&(key, record))?;
    save_receipt_in(db, project, key, &hash, record)?;
    Ok(hash)
}

fn stored_hash(db: &Connection, project: &str, key: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT request_hash FROM knowledge_operation_receipts WHERE operation_id=?1 AND project_id=?2",
        params![key,project], |row|row.get(0)).optional()?)
}

// Only the request that inserted the reservation receives a confirmation handle.
pub(crate) struct Pending {
    project: String,
    slot: String,
    reservation_hash: String,
    nonce: String,
    frame: String,
}

pub(super) fn reserve_in(
    tx: &Transaction<'_>,
    actor: &HookInvocation,
    task: &str,
    header: Header,
    ordinal: usize,
    nonce: &str,
    frame: &str,
) -> Result<Option<Pending>> {
    ensure!(
        ordinal < header.total
            && header.total <= MAX_PAGES
            && !nonce.is_empty()
            && digest(frame)
            && digest(&header.revision),
        INVALID
    );
    let project = &actor.project_id;
    let group = format!(
        "{}{}",
        prefix(project, task, &actor.attempt_id)?,
        header.group()?
    );
    let key = format!("{group}:h");
    let record = Record::DecisionResponse { version: 1, header };
    let header_hash = match stored_hash(tx, project, &key)? {
        Some(hash) if hash != json_hash(&(&key, &record))? => return Ok(None),
        Some(hash) => hash,
        None => insert_in(tx, project, &key, &record)?,
    };
    let slot = format!("{group}:{ordinal:04}");
    let key = format!("{slot}:r");
    if stored_hash(tx, project, &key)?.is_some()
        || stored_hash(tx, project, &format!("{slot}:c"))?.is_some()
    {
        return Ok(None);
    }
    let nonce = hash_text(nonce);
    let reservation_hash = insert_in(
        tx,
        project,
        &key,
        &Record::Reserved {
            version: 1,
            header_hash,
            nonce: nonce.clone(),
            frame: frame.into(),
        },
    )?;
    Ok(Some(Pending {
        project: project.clone(),
        slot,
        reservation_hash,
        nonce,
        frame: frame.into(),
    }))
}

impl Pending {
    pub(crate) fn matches(&self, nonce: &str, bytes: &[u8]) -> bool {
        bytes.last() == Some(&b'\n')
            && self.nonce == hash_text(nonce)
            && self.frame == frame_digest(bytes)
    }

    pub(crate) fn confirm_in(self, tx: &Transaction<'_>) -> Result<()> {
        ensure!(
            stored_hash(tx, &self.project, &format!("{}:r", self.slot))?.as_ref()
                == Some(&self.reservation_hash),
            INVALID
        );
        insert_in(
            tx,
            &self.project,
            &format!("{}:c", self.slot),
            &Record::Confirmed {
                version: 1,
                reservation_hash: self.reservation_hash,
            },
        )?;
        Ok(())
    }
}

fn verify_header(header: &Header, manifest: &KnowledgeManifest, group: &str) -> Result<()> {
    ensure!(
        header.group()? == group
            && header.manifest_id == manifest.id
            && header.frozen_block_hash == manifest.preview.block_hash
            && (1..=MAX_PAGES).contains(&header.total)
            && (header.section != Section::Direct || header.total == 1)
            && digest(&header.invocation)
            && digest(&header.revision)
            && !header.generation.is_empty()
            && !header.decisions.is_empty(),
        INVALID
    );
    let frozen: Value = serde_json::from_str(&manifest.preview.block)?;
    let mut entries = frozen["entries"].as_array().context(INVALID)?.iter();
    let mut eligible = Vec::new();
    let mut positions = header.decisions.iter().copied().peekable();
    for (index, item) in manifest.preview.items.iter().enumerate() {
        if item.disposition != KnowledgeDisposition::Included {
            continue;
        }
        let text = entries.next().context(INVALID)?;
        if let Some(evidence) = &item.decision {
            if positions.next_if_eq(&index).is_none() {
                continue;
            }
            ensure!(evidence.recipients.contains(&header.role), INVALID);
        }
        ensure!(json_hash(text)? == item.text_hash, INVALID);
        eligible.push(text.clone());
    }
    ensure!(
        entries.next().is_none()
            && positions.next().is_none()
            && hash_text(&wrapped_block(&eligible)?) == header.block_hash,
        INVALID
    );
    Ok(())
}

fn group_in(
    db: &Connection,
    project: &str,
    manifest: &KnowledgeManifest,
    prefix: &str,
    group: &str,
) -> Result<Group> {
    let key = format!("{prefix}{group}");
    // Descending keys put the header first, then each reservation before its confirmation.
    let mut statement = db.prepare(
        "SELECT operation_id,project_id,request_hash,created_at,
                CASE WHEN length(CAST(result_json AS BLOB))<=262144 THEN result_json END
         FROM knowledge_operation_receipts WHERE operation_id>?1 AND operation_id<?2
         ORDER BY operation_id DESC LIMIT ?3",
    )?;
    let mut rows = statement.query(params![
        format!("{key}:"),
        format!("{key};"),
        MAX_PAGES * 2 + 2
    ])?;
    let mut header = None;
    let mut reserved = 0;
    let mut confirmed = 0;
    let mut previous = None;
    let mut latest = String::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let hash: String = row.get(2)?;
        let date: String = row.get(3)?;
        let raw = row.get::<_, Option<String>>(4)?.context(INVALID)?;
        let record: Record = serde_json::from_str(&raw)?;
        ensure!(
            row.get::<_, String>(1)? == project && json_hash(&(&id, &record))? == hash,
            INVALID
        );
        time(&date)?;
        latest = latest.max(date);
        if let Record::DecisionResponse {
            version: 1,
            header: value,
        } = record
        {
            ensure!(id == format!("{key}:h") && header.is_none(), INVALID);
            verify_header(&value, manifest, group)?;
            header = Some((value, hash));
            continue;
        }
        let (metadata, expected) = header.as_ref().context(INVALID)?;
        let (slot, phase) = id.rsplit_once(':').context(INVALID)?;
        let ordinal = slot.rsplit_once(':').context(INVALID)?.1.parse::<usize>()?;
        ensure!(
            ordinal < metadata.total && slot == format!("{key}:{ordinal:04}"),
            INVALID
        );
        match record {
            Record::Reserved {
                version: 1,
                header_hash,
                nonce,
                frame,
            } => {
                ensure!(
                    phase == "r" && header_hash == *expected && digest(&nonce) && digest(&frame),
                    INVALID
                );
                previous = Some((ordinal, hash));
                reserved += 1;
            }
            Record::Confirmed {
                version: 1,
                reservation_hash,
            } => {
                ensure!(
                    phase == "c" && previous.take() == Some((ordinal, reservation_hash)),
                    INVALID
                );
                confirmed += 1;
            }
            _ => bail!(INVALID),
        }
    }
    let (header, _) = header.context(INVALID)?;
    ensure!(reserved > 0 && reserved <= header.total, INVALID);
    Ok(Group {
        group: group.into(),
        section: header.section,
        role: header.role,
        generation: header.generation,
        revision: header.revision,
        block_hash: header.block_hash,
        positions: header.decisions,
        total: header.total,
        reserved,
        confirmed,
        updated_at: latest,
        delivery: if confirmed == header.total {
            Delivery::LocallyFlushed
        } else {
            Delivery::Unknown
        },
    })
}

pub(super) fn page_in(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
    manifest: &KnowledgeManifest,
    after: Option<&str>,
    limit: usize,
) -> Result<Page> {
    let prefix = prefix(project, task, attempt)?;
    ensure!(after.is_none_or(digest), "Invalid receipt cursor");
    if let Some(cursor) = after {
        ensure!(
            stored_hash(db, project, &format!("{prefix}{cursor}:h"))?.is_some(),
            "Invalid receipt cursor"
        );
    }
    let mut lower = after.map_or_else(|| prefix.clone(), |cursor| format!("{prefix}{cursor};"));
    let upper = format!("{prefix}g");
    let mut items: Vec<Group> = Vec::new();
    let mut next = None;
    let mut seek = db.prepare(
        "SELECT operation_id FROM knowledge_operation_receipts
         WHERE operation_id>?1 AND operation_id<?2 AND length(operation_id)>128 ORDER BY operation_id LIMIT 1")?;
    while let Some(id) = seek
        .query_row(params![lower, upper], |row| row.get::<_, String>(0))
        .optional()?
    {
        let (group, _) = id
            .strip_prefix(&prefix)
            .and_then(|s| s.split_once(':'))
            .context(INVALID)?;
        ensure!(digest(group), INVALID);
        if items.len() == limit {
            next = items.last().map(|item| item.group.clone());
            break;
        }
        items.push(group_in(db, project, manifest, &prefix, group)?);
        lower = format!("{prefix}{group};");
    }
    let partial = next.is_some()
        || after.is_some()
        || items.iter().any(|item| item.delivery == Delivery::Unknown);
    let delivery = if partial {
        Delivery::Partial
    } else if items.is_empty() {
        Delivery::Unverified
    } else {
        Delivery::LocallyFlushed
    };
    Ok(Page {
        items,
        next,
        partial,
        delivery,
    })
}
