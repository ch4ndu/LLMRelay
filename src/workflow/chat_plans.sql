CREATE TABLE chat_plan_versions (
    project_id TEXT NOT NULL REFERENCES projects(id),
    chat_id TEXT NOT NULL,
    epoch TEXT NOT NULL,
    version INTEGER NOT NULL CHECK(version > 0),
    digest TEXT NOT NULL,
    plan_json TEXT NOT NULL CHECK(json_valid(plan_json)),
    actor_key TEXT NOT NULL DEFAULT 'human_control' CHECK(actor_key='human_control'),
    save_id TEXT NOT NULL,
    saved_at TEXT NOT NULL,
    approval_id TEXT,
    approved_at TEXT,
    creation_id TEXT,
    created_at TEXT,
    PRIMARY KEY(project_id, chat_id, epoch, version),
    CHECK((approval_id IS NULL) = (approved_at IS NULL)),
    CHECK((creation_id IS NULL) = (created_at IS NULL)),
    CHECK(creation_id IS NULL OR approval_id IS NOT NULL)
);

CREATE TABLE chat_plan_links (
    project_id TEXT NOT NULL,
    chat_id TEXT NOT NULL,
    epoch TEXT NOT NULL,
    item_id TEXT NOT NULL COLLATE NOCASE,
    origin_version INTEGER NOT NULL,
    prerequisite_id TEXT COLLATE NOCASE,
    idea_id TEXT NOT NULL COLLATE NOCASE UNIQUE REFERENCES ideas(id),
    task_id TEXT UNIQUE,
    PRIMARY KEY(project_id, chat_id, epoch, item_id),
    FOREIGN KEY(project_id, chat_id, epoch, origin_version)
        REFERENCES chat_plan_versions(project_id, chat_id, epoch, version),
    FOREIGN KEY(project_id, chat_id, epoch, prerequisite_id)
        REFERENCES chat_plan_links(project_id, chat_id, epoch, item_id) DEFERRABLE INITIALLY DEFERRED,
    CHECK(prerequisite_id IS NOT item_id)
);

CREATE TRIGGER chat_plan_version_guard BEFORE UPDATE ON chat_plan_versions
WHEN OLD.project_id IS NOT NEW.project_id OR OLD.chat_id IS NOT NEW.chat_id
  OR OLD.epoch IS NOT NEW.epoch OR OLD.version IS NOT NEW.version
  OR OLD.digest IS NOT NEW.digest OR OLD.plan_json IS NOT NEW.plan_json
  OR OLD.save_id IS NOT NEW.save_id OR OLD.saved_at IS NOT NEW.saved_at
  OR (OLD.approval_id IS NOT NULL AND (OLD.approval_id IS NOT NEW.approval_id OR OLD.approved_at IS NOT NEW.approved_at))
  OR (OLD.creation_id IS NOT NULL AND (OLD.creation_id IS NOT NEW.creation_id OR OLD.created_at IS NOT NEW.created_at))
BEGIN SELECT RAISE(ABORT,'Saved Chat decisions cannot be changed.'); END;

CREATE TRIGGER chat_plan_version_keep BEFORE DELETE ON chat_plan_versions
BEGIN SELECT RAISE(ABORT,'Keep the saved Chat decision.'); END;

CREATE TRIGGER chat_plan_link_guard BEFORE UPDATE ON chat_plan_links
WHEN OLD.project_id IS NOT NEW.project_id OR OLD.chat_id IS NOT NEW.chat_id
  OR OLD.epoch IS NOT NEW.epoch OR OLD.item_id COLLATE BINARY IS NOT NEW.item_id
  OR OLD.origin_version IS NOT NEW.origin_version OR OLD.idea_id COLLATE BINARY IS NOT NEW.idea_id
  OR OLD.prerequisite_id COLLATE BINARY IS NOT NEW.prerequisite_id
  OR OLD.task_id IS NOT NULL OR NEW.task_id IS NULL
  OR NOT EXISTS(SELECT 1 FROM ideas WHERE id=OLD.idea_id AND snapshot_json IS NOT NULL)
  OR NOT EXISTS(SELECT 1 FROM tasks WHERE id=NEW.task_id COLLATE BINARY AND project_id=OLD.project_id AND lifecycle='backlog')
BEGIN SELECT RAISE(ABORT,'This Chat draft cannot be assigned to another task.'); END;

CREATE TRIGGER chat_plan_link_keep BEFORE DELETE ON chat_plan_links
BEGIN SELECT RAISE(ABORT,'Keep the original Chat draft link.'); END;

CREATE TRIGGER chat_plan_idea_guard BEFORE UPDATE ON ideas
WHEN EXISTS(SELECT 1 FROM chat_plan_links l WHERE l.idea_id=OLD.id AND (
    OLD.snapshot_json IS NULL OR OLD.id COLLATE BINARY IS NOT NEW.id OR NEW.version!=OLD.version+1
    OR (NEW.snapshot_json IS NOT NULL AND json_extract(NEW.snapshot_json,'$.project_id') IS NOT l.project_id)
    OR NEW.converted_task_id COLLATE BINARY IS NOT l.task_id))
BEGIN SELECT RAISE(ABORT,'Refresh this Chat draft and review its project and prerequisite.'); END;

CREATE TRIGGER chat_plan_idea_keep BEFORE DELETE ON ideas
WHEN EXISTS(SELECT 1 FROM chat_plan_links WHERE idea_id=OLD.id)
BEGIN SELECT RAISE(ABORT,'Keep the original Chat draft identity.'); END;

CREATE TRIGGER chat_plan_idea_replace BEFORE INSERT ON ideas
WHEN EXISTS(SELECT 1 FROM chat_plan_links WHERE idea_id=NEW.id)
BEGIN SELECT RAISE(ABORT,'This Chat draft identity was already used.'); END;

CREATE TRIGGER chat_plan_task_replace BEFORE INSERT ON tasks
WHEN EXISTS(SELECT 1 FROM chat_plan_links WHERE task_id=NEW.id)
BEGIN SELECT RAISE(ABORT,'This task ID belongs to a previous Chat draft.'); END;

CREATE TRIGGER chat_plan_version_insert AFTER INSERT ON chat_plan_versions
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER chat_plan_version_update AFTER UPDATE ON chat_plan_versions
WHEN OLD.approval_id IS NOT NEW.approval_id OR OLD.creation_id IS NOT NEW.creation_id
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER chat_plan_link_insert AFTER INSERT ON chat_plan_links
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER chat_plan_link_update AFTER UPDATE ON chat_plan_links
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;
