pub(super) fn seed_project_test(db: &rusqlite::Connection, project: &str) {
    db.execute(
        "INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,
             command_kind,executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,
             relevant_inputs_json,invalidation_json,original_text)
         SELECT 'setup-test-'||active_config_revision_id,project_id,active_config_revision_id,
             'setup-test','focused','structured_argv','/usr/bin/true','[]','.',30,'[]','[]','{}','Check fixture'
         FROM trip_project_state s WHERE project_id=?1 AND active_config_revision_id IS NOT NULL
             AND NOT EXISTS(SELECT 1 FROM trip_verification_checks WHERE config_revision_id=s.active_config_revision_id AND enabled=1)",
        [project],
    ).unwrap();
}

/// A project that passed setup with an older CLI. These saved scopes permit
/// intake but cannot authorize a launch with the current test executable.
pub(super) fn seed_previous_project_checks(db: &rusqlite::Connection, project: &str) {
    seed_project_test(db, project);
    db.execute(
        "INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,
                                  evidence_reference,gaps_json,checked_at,proof_json)
         SELECT 'old-'||r.id||role.key,json_extract(role.value,'$.provider'),'previous-cli',
                role.key,'interactive_pty','old-'||r.id||role.key,'supported','fixture','[]','2025-01-01T00:00:00Z',
                json_object('model',json_extract(role.value,'$.model'),'effort',json_extract(role.value,'$.effort'),
                  'runtime_scopes',json_array(json_object('project_id',s.project_id,'task_id',NULL,
                     'setup_operation_id',so.id,'fixture_project_id',so.fixture_project_id,
                     'fixture_repository_identity',fixture.repository_identity,'profiles',json_array(json_object('role',role.key,'source','project_default',
                         'capability_key','old-'||r.id||role.key,'project_config_revision_id',r.id,
                         'project_configuration_hash',r.configuration_hash)))))
         FROM trip_project_state s JOIN projects p ON p.id=s.project_id
         JOIN trip_config_revisions r ON r.id=s.active_config_revision_id
         JOIN trip_setup_operations so ON so.id=s.setup_operation_id
         JOIN projects fixture ON fixture.id=so.fixture_project_id
         JOIN json_each(p.settings_json,'$.roles') role WHERE p.id=?1",
        [project],
    ).unwrap();
}
