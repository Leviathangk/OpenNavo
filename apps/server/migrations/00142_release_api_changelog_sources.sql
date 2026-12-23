-- +goose Up
SET LOCAL lock_timeout = '5s';
-- Support declarative official JSON release API sources alongside GitHub Releases.
-- Add CHECK constraints NOT VALID so metadata locks commit without scanning existing rows;
-- 00143 validates both constraints independently under SHARE UPDATE EXCLUSIVE.
ALTER TABLE changelog_sources DROP CONSTRAINT IF EXISTS changelog_sources_type_check;
ALTER TABLE changelog_sources ADD CONSTRAINT changelog_sources_type_check
  CHECK (type IN ('github_releases','release_api','sparkle','webpage','homebrew_commits')) NOT VALID;

ALTER TABLE releases DROP CONSTRAINT IF EXISTS releases_source_check;
ALTER TABLE releases ADD CONSTRAINT releases_source_check
  CHECK (source IN ('github_release','release_api','sparkle','webpage','manual','editorial')) NOT VALID;

-- +goose Down
SET LOCAL lock_timeout = '5s';
-- Remove release_api rows (and cascaded release_i18n translations) before restoring the
-- pre-00142 CHECK constraints so rollback succeeds even after release_api ingestion has run.
DELETE FROM releases WHERE source = 'release_api';
DELETE FROM changelog_sources WHERE type = 'release_api';

-- Restore the pre-00142 CHECK constraints NOT VALID so rollback enforces new writes immediately
-- without scanning existing rows under ACCESS EXCLUSIVE; operators may optionally run
-- ALTER TABLE ... VALIDATE CONSTRAINT ... online afterwards under SHARE UPDATE EXCLUSIVE.
ALTER TABLE releases DROP CONSTRAINT IF EXISTS releases_source_check;
ALTER TABLE releases ADD CONSTRAINT releases_source_check
  CHECK (source IN ('github_release','sparkle','webpage','manual','editorial')) NOT VALID;

ALTER TABLE changelog_sources DROP CONSTRAINT IF EXISTS changelog_sources_type_check;
ALTER TABLE changelog_sources ADD CONSTRAINT changelog_sources_type_check
  CHECK (type IN ('github_releases','sparkle','webpage','homebrew_commits')) NOT VALID;
