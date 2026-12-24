use super::*;
use crate::domain::HumanCommand;
use crate::workflow::mobile::{Marker, Side};

pub(super) fn submit(
    call: &Call<'_>,
    task: &str,
    file: &FileRef,
    range: &LineRange,
    text: &str,
) -> Result<Value> {
    let intent = call.write()?;
    ensure!(
        summary::text(text)
            && text.len() <= 2048
            && !sensitive(text)
            && text.lines().all(|s| plain(s) != HIDDEN),
        Failure::Invalid
    );
    let detail = comparison::detail(call, task, file)?;
    detail.validate(range)?;
    let side = match range.side {
        LineSide::Old => "Old",
        LineSide::New => "New",
    };
    let base = if file.prior.is_empty() {
        "baseline"
    } else {
        "previous review"
    };
    let body = format!(
        "Review {} · {base} · {} · {side} lines {}–{} · hunk {}\n{}",
        file.revision, detail.name, range.first, range.last, range.hunk, text
    );
    call.command(
        HumanCommand::AddTaskComment {
            operation_id: intent.id.clone(),
            task_id: task.into(),
            body,
        },
        |tx| {
            ensure!(
                call.scope.allows(call.project, Feature::Review),
                Failure::Unauthorized
            );
            // The immutable preview is already resolved. Never lock the store or
            // open files again inside the transaction.
            detail.verify(tx, task)?;
            detail.validate(range)?;
            Ok(Marker::Feedback {
                attempt: detail.source.attempt.clone(),
                publication: detail.source.publication.clone(),
                snapshot: detail.source.snapshot.clone(),
                revision: file.revision.clone(),
                file: file.id.clone(),
                hunk: range.hunk.clone(),
                first: range.first,
                last: range.last,
                side: match range.side {
                    LineSide::Old => Side::Old,
                    LineSide::New => Side::New,
                },
            })
        },
    )
}

pub(super) fn history(call: &Call<'_>, task: &str, file: &FileRef, offset: u32) -> Result<Value> {
    ensure!(call.intent.is_none(), Failure::Invalid);
    let detail = comparison::detail(call, task, file)?;
    call.read(|db,_,_| {
        detail.verify(db,task)?;
        let mut statement = db.prepare(
            "WITH feedback AS (
               SELECT json_extract(result_json,'$.entity_id') comment_id,
                 json_extract(result_json,'$.detail.mobile.marker') marker
               FROM operation_receipts WHERE operation_kind='mobile_companion'
                AND json_extract(result_json,'$.entity_kind')='comment'
                AND json_extract(result_json,'$.state')='comment_added'
                AND json_extract(result_json,'$.detail.mobile.key.project')=?1
                AND json_extract(result_json,'$.detail.mobile.key.target.task')=?2
                AND json_extract(result_json,'$.detail.mobile.key.feature')='feedback'
             ) SELECT c.body,c.created_at,json_extract(f.marker,'$.side'),
               json_extract(f.marker,'$.first'),json_extract(f.marker,'$.last'),json_extract(f.marker,'$.hunk')
             FROM feedback f JOIN task_comments c ON c.id=f.comment_id AND c.task_id=?2
             WHERE json_extract(f.marker,'$.kind')='feedback' AND json_extract(f.marker,'$.attempt')=?3
               AND json_extract(f.marker,'$.publication')=?4 AND json_extract(f.marker,'$.snapshot')=?5
               AND json_extract(f.marker,'$.revision')=?6 AND json_extract(f.marker,'$.file')=?7
             ORDER BY c.rowid DESC LIMIT ?8 OFFSET ?9")?;
        let mut rows = statement.query(params![call.project,task,detail.source.attempt,detail.source.publication,
            detail.source.snapshot,file.revision,file.id,PAGE+1,offset])?;
        let mut items = Vec::new();
        while let Some(row) = rows.next()? {
            let body:String = row.get(0)?;
            let (_,text) = body.split_once('\n').context(Failure::Blocked)?;
            items.push(json!({"text":excerpt_text(text,2048),"at":summary::millis(&row.get::<_,String>(1)?)?,
                "range":{"side":row.get::<_,String>(2)?,"first":row.get::<_,u64>(3)?,
                    "last":row.get::<_,u64>(4)?,"hunk":row.get::<_,String>(5)?}}));
        }
        let mut data = page(items,offset);
        data["name"] = json!(detail.name);
        Ok(data)
    })
}
