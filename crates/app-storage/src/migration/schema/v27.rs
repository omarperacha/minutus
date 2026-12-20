pub(in crate::migration) const MIGRATION_27: &str = r"
ALTER TABLE conversations ADD COLUMN glimmer_replaced INTEGER NOT NULL DEFAULT 0
    CHECK (glimmer_replaced IN (0, 1));

UPDATE projects SET model_id = NULL, model_version = NULL
WHERE model_id = 'meta-models/muse-glimmer-30b';

DELETE FROM settings WHERE key = 'selected_model' AND
    CASE WHEN json_type(value_json, '$.value') = 'text' AND json_valid(json_extract(value_json, '$.value'))
        THEN coalesce(
            json_extract(json_extract(value_json, '$.value'), '$.explicitModel.modelId'),
            json_extract(json_extract(value_json, '$.value'), '$.modelId')
        )
    END = 'meta-models/muse-glimmer-30b';

DELETE FROM external_model_registrations WHERE model_id LIKE 'meta-models/muse-glimmer-30b@%';
DELETE FROM provider_model_installs WHERE model_id = 'meta-models/muse-glimmer-30b';
DELETE FROM models WHERE id LIKE 'meta-models/muse-glimmer-30b@%';

INSERT INTO schema_migrations (version, name) VALUES (27, 'retire_muse_glimmer');
";
