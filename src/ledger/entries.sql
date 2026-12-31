SELECT withdrawn.entry_id IS NOT NULL AS citation_unavailable, l.id, l.sequence, l.kind, l.task_id, l.attempt_id, l.created_at,
       l.supersedes, replacement.id AS superseded_by, l.source_id, t.title, t.archived_at,
       g.provider, g.role, a.base_revision,
       CASE WHEN json_valid(w.policy_json)
            THEN coalesce(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')
       END AS workspace,
       CASE WHEN l.kind='check' THEN c.candidate_hash
            WHEN json_valid(r.metadata_json) THEN json_extract(r.metadata_json,'$.candidate_hash')
       END AS candidate,
       CASE l.kind
         WHEN 'assessment' THEN
            CASE WHEN s.id IS NOT NULL AND json_valid(r.metadata_json)
                      AND coalesce(json_extract(r.metadata_json,'$.runtime_report_format'),'')!='functional-v2'
                 THEN substr(r.summary,1,4096) END
         WHEN 'decision' THEN CASE WHEN json_valid(e.detail_json) THEN json_extract(e.detail_json,'$.state') END
         WHEN 'check' THEN coalesce(c.suite_name,'Check') || ' · ' || c.status
         WHEN 'knowledge' THEN json_extract(k.body_json,'$.title') || ' · ' || json_extract(k.body_json,'$.statement')
         WHEN 'correction' THEN l.correction END AS content,
       CASE WHEN length(r.evidence_json)<=65536 THEN r.evidence_json END AS evidence,
       coalesce(c.status,r.outcome) AS status,
       k.content_hash AS knowledge_hash
FROM project_ledger l
LEFT JOIN withdrawn_lessons withdrawn ON withdrawn.entry_id=l.id AND withdrawn.project_id=l.project_id
LEFT JOIN project_ledger replacement ON replacement.project_id=l.project_id AND replacement.supersedes=l.id
LEFT JOIN tasks t ON t.project_id=l.project_id AND t.id=l.task_id
LEFT JOIN attempts a ON a.task_id=t.id AND a.id=l.attempt_id
LEFT JOIN workspaces w ON w.attempt_id=a.id
LEFT JOIN role_results r ON l.kind='assessment' AND r.id=l.source_id
LEFT JOIN role_generations g ON g.attempt_id=a.id AND g.id=r.role_generation_id
LEFT JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.validation_cell IS NULL
LEFT JOIN check_runs c ON l.kind='check' AND c.attempt_id=a.id AND c.id=l.source_id
LEFT JOIN audit_events e ON l.kind='decision' AND e.id=l.source_id AND e.entity_kind='task'
    AND e.entity_id=t.id AND e.event_code='human.command.applied' AND e.actor_kind='human'
LEFT JOIN knowledge_events ke ON l.kind='knowledge' AND ke.id=l.source_id AND ke.kind='approved'
LEFT JOIN knowledge_entries entry ON entry.id=ke.entry_id AND entry.project_id=l.project_id AND entry.archived_at IS NULL
LEFT JOIN knowledge_revisions k ON k.entry_id=entry.id AND k.id=entry.approved_revision_id AND k.id=ke.revision_id
WHERE l.project_id=:project AND l.sequence<:before
  AND (:role_attempt IS NULL OR (withdrawn.entry_id IS NULL AND
       (l.kind!='knowledge' OR (k.id IS NOT NULL AND NOT EXISTS(
           SELECT 1 FROM knowledge_manifests m
           JOIN knowledge_manifest_items i ON i.manifest_id=m.id
           WHERE m.attempt_id=:role_attempt AND i.entry_id=ke.entry_id
             AND json_type(m.manifest_json,'$.request.selection['||i.position||'].decision') IS NOT NULL
       )))))
  AND (:task IS NULL OR l.task_id=:task)
  AND (:id IS NULL OR l.id=:id)
  AND (:kind IS NULL OR l.kind=:kind)
  AND (:from_date IS NULL OR julianday(l.created_at)>=julianday(:from_date))
  AND (:until IS NULL OR julianday(l.created_at)<julianday(:until))
ORDER BY l.sequence DESC
LIMIT :scan
