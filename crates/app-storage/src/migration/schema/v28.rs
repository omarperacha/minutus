pub(in crate::migration) const MIGRATION_28: &str = "
CREATE TABLE steering_tasks (
    id TEXT PRIMARY KEY NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    predecessor TEXT UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('active', 'stopped', 'final', 'interrupted')),
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    pass_id TEXT,
    UNIQUE (conversation_id, id)
) STRICT;
CREATE UNIQUE INDEX steering_one_active ON steering_tasks(conversation_id) WHERE state = 'active';
CREATE INDEX steering_task_conversation ON steering_tasks(conversation_id);

CREATE TABLE steering_receipts (
    task_id TEXT NOT NULL REFERENCES steering_tasks(id) ON DELETE CASCADE,
    send_id TEXT NOT NULL,
    commitment TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK (disposition IN ('accepted', 'stopped', 'final', 'interrupted')),
    revision INTEGER,
    message_id TEXT UNIQUE,
    pending_text TEXT,
    received_at TEXT NOT NULL,
    incorporated_pass TEXT,
    PRIMARY KEY (task_id, send_id),
    UNIQUE (task_id, revision),
    CHECK ((disposition = 'accepted' AND revision IS NOT NULL AND revision > 0 AND message_id IS NOT NULL)
           OR (disposition <> 'accepted' AND revision IS NULL AND message_id IS NULL
               AND pending_text IS NULL AND incorporated_pass IS NULL))
) STRICT;

CREATE TABLE steering_passes (
    task_id TEXT NOT NULL REFERENCES steering_tasks(id) ON DELETE CASCADE,
    pass_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    worked INTEGER NOT NULL DEFAULT 0 CHECK (worked IN (0, 1)),
    PRIMARY KEY (task_id, pass_id)
) STRICT;

CREATE TABLE steering_effects (
    task_id TEXT NOT NULL,
    pass_id TEXT NOT NULL,
    owner TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    disposition TEXT NOT NULL CHECK (disposition IN ('unresolved', 'verified', 'consumed')),
    PRIMARY KEY (owner, attempt_id),
    FOREIGN KEY (task_id, pass_id) REFERENCES steering_passes(task_id, pass_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX steering_effect_pass ON steering_effects(task_id, pass_id);

CREATE TABLE steering_deleted_conversations (id TEXT PRIMARY KEY NOT NULL) STRICT;
CREATE TRIGGER steering_retain_deleted_identity BEFORE DELETE ON conversations
WHEN EXISTS (SELECT 1 FROM steering_tasks WHERE conversation_id = OLD.id)
BEGIN
    INSERT INTO steering_deleted_conversations (id) VALUES (OLD.id);
END;
CREATE TRIGGER steering_prevent_resurrection BEFORE INSERT ON conversations
WHEN EXISTS (SELECT 1 FROM steering_deleted_conversations WHERE id = NEW.id)
BEGIN
    SELECT RAISE(ABORT, 'deleted steering conversation');
END;

INSERT INTO schema_migrations (version, name) VALUES (28, 'steering_intake');
";
