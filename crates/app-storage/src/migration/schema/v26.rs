pub(in crate::migration) const MIGRATION_26: &str = "
CREATE TABLE installed_skills (
    id TEXT PRIMARY KEY NOT NULL CHECK(length(id) = 36),
    name TEXT UNIQUE NOT NULL CHECK(length(name) BETWEEN 1 AND 64),
    revision TEXT NOT NULL CHECK(length(revision) = 64),
    details TEXT NOT NULL CHECK(length(CAST(details AS BLOB)) <= 65536),
    snapshot BLOB NOT NULL CHECK(length(snapshot) BETWEEN 1 AND 34603008),
    enabled INTEGER NOT NULL CHECK(enabled IN (0, 1)),
    explicit_only INTEGER NOT NULL CHECK(explicit_only IN (0, 1))
) STRICT;
INSERT INTO schema_migrations(version, name) VALUES (26, 'installed_skill_snapshots');
";
