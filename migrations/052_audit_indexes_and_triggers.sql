CREATE INDEX IF NOT EXISTS tasks_project_history ON tasks(project_id,id);
CREATE INDEX IF NOT EXISTS attempts_task_history ON attempts(task_id,created_at,id);
CREATE INDEX IF NOT EXISTS sessions_role_generation ON sessions(role_generation_id);
CREATE INDEX IF NOT EXISTS hook_events_session_event ON hook_events(session_id,event_name);
CREATE INDEX IF NOT EXISTS conversation_requests_recent
ON conversation_requests(conversation_id,created_at DESC,generation,request_id);
CREATE INDEX IF NOT EXISTS conversation_events_turn
ON conversation_events(conversation_id,generation,native_thread_id,native_turn_id,kind,sequence);
CREATE INDEX IF NOT EXISTS permission_requests_pending_session
ON permission_requests(state,session_id) WHERE state='pending';
CREATE INDEX IF NOT EXISTS role_generations_attempt_history ON role_generations(attempt_id,id);

CREATE TRIGGER state_revision_conversation_requests_insert AFTER INSERT ON conversation_requests
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_conversation_requests_update AFTER UPDATE ON conversation_requests
BEGIN UPDATE state_revision SET revision=revision+1; END;
