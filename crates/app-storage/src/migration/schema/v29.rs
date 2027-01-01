pub(in crate::migration) const MIGRATION_29: &str = "
CREATE TABLE steering_owner_windows (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL,
    pass_id TEXT NOT NULL,
    FOREIGN KEY (task_id, pass_id) REFERENCES steering_passes(task_id, pass_id) ON DELETE CASCADE
) STRICT;
CREATE UNIQUE INDEX steering_one_owner_window ON steering_owner_windows(task_id);


CREATE TABLE steering_artifact_attempts (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL CHECK (owner = 'skill-artifact-save'),
    target_commitment TEXT NOT NULL,
    content_commitment TEXT NOT NULL,
    FOREIGN KEY (owner, attempt_id) REFERENCES steering_effects(owner, attempt_id) ON DELETE CASCADE
) STRICT;

INSERT INTO schema_migrations (version, name) VALUES (29, 'steering_owner_window');
";
