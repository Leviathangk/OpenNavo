-- +goose NO TRANSACTION
-- +goose Up
-- Isolate caller-supplied agent X-Request-ID uniqueness per client_id while canonical request_id
-- is generated server-side, preventing cross-client request_id squatting DoS.
ALTER TABLE agent_call_logs ADD COLUMN IF NOT EXISTS client_request_id TEXT;
CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS agent_call_logs_client_request_id_uidx
  ON agent_call_logs(client_id, client_request_id)
  WHERE client_id IS NOT NULL AND client_request_id IS NOT NULL;

-- +goose Down
DROP INDEX CONCURRENTLY IF EXISTS agent_call_logs_client_request_id_uidx;
ALTER TABLE agent_call_logs DROP COLUMN IF EXISTS client_request_id;
