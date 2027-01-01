SET LOCAL lock_timeout = '5s';

DROP TABLE mcp_upload_chunks;
DROP TABLE mcp_upload_sessions, mcp_confirmations, mcp_handoffs;

DROP VIEW ubs_dev_diagnostics.activity, ubs_dev_diagnostics.locks, ubs_dev_diagnostics.backlog;
DROP SCHEMA ubs_dev_diagnostics;
