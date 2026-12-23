-- +goose NO TRANSACTION
-- +goose Up
-- 00142 installs the release_api CHECK constraints NOT VALID so writes are enforced
-- immediately without scanning existing rows under ACCESS EXCLUSIVE. Each validation
-- commits independently under SHARE UPDATE EXCLUSIVE; retries are idempotent.
ALTER TABLE changelog_sources VALIDATE CONSTRAINT changelog_sources_type_check;
ALTER TABLE releases VALIDATE CONSTRAINT releases_source_check;

-- +goose Down
-- Validation does not change accepted data; rolling back 00142 removes release_api rows
-- and restores the earlier CHECK constraints.
SELECT 1;
