SET LOCAL lock_timeout = '5s';

DROP TABLE binary_interface_evidence;
DROP TABLE scc_suppression;

-- Update only current options. Frozen policies and audit entries retain their
-- historical payloads; this migration is not a user policy change.
UPDATE scc_project_policy
SET options = options - ARRAY['equivalence', 'scope', 'internal_edges', 'downstream_edges']
WHERE options ?| ARRAY['equivalence', 'scope', 'internal_edges', 'downstream_edges'];
