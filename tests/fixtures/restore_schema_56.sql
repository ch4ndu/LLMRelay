DROP TABLE lesson_proofs;
DROP INDEX lesson_by_task;
ALTER TABLE lesson_receipts DROP COLUMN reasons_json;
ALTER TABLE lesson_selections DROP COLUMN generation;
DROP VIEW withdrawn_lessons;
DROP TABLE lesson_withdrawals;
DROP TABLE memory_operations;
DROP TABLE project_memory;
PRAGMA user_version=56;
