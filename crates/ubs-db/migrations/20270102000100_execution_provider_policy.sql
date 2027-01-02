ALTER TABLE resource_policies DROP CONSTRAINT resource_policies_isolation_policy_check;
ALTER TABLE resource_policies RENAME COLUMN isolation_policy TO execution_provider;

UPDATE resource_policies
SET execution_provider = CASE execution_provider
    WHEN 'any' THEN 'auto'
    WHEN 'vm' THEN 'k8s-kata'
END
WHERE execution_provider IN ('any', 'vm');

ALTER TABLE resource_policies ADD CONSTRAINT resource_policies_execution_provider_check
    CHECK (execution_provider IN ('auto', 'kvm', 'podman', 'k8s-userns', 'k8s-kata'));
