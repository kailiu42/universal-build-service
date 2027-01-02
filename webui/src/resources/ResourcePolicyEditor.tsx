import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useId } from "react";
import type { Schema } from "../api/client";
import {
  resourceOptions,
  resourcePolicyOptions,
  type ResourcePolicyTarget,
  useReplaceResourcePolicy,
} from "../api/queries/resources";
import { useSession } from "../auth";
import { AssignmentEditor } from "../components/AssignmentEditor";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { compareOptionLabels } from "../lib/compareOptionLabels";
import { noData } from "./format";
import {
  executionProviderRestriction,
  formatResourceLimit,
  type NumericLimit,
  numericLimits,
  type ResourcePolicyDraft,
  serializeResourcePolicy,
  unsafeResourceLimit,
} from "./limits";

type ExecutionProvider = Schema["ResourceExecutionProvider"];
type Permissions = Schema["ResourcePolicyPermissions"];
type Changes = NonNullable<ResourcePolicyDraft["changes"]>;
type Update = (
  change: (body: ResourcePolicyDraft) => ResourcePolicyDraft,
) => void;

const executionProviderLabels: Record<ExecutionProvider, string> = {
  auto: "Automatic (scheduler selects)",
  "k8s-kata": "Kubernetes (Kata VM)",
  "k8s-userns": "Kubernetes (user namespaces)",
  kvm: "KVM (virtual machine)",
  podman: "Podman (container)",
};
const executionProviderChoices = [
  null,
  "auto",
  "k8s-kata",
  "k8s-userns",
  "kvm",
  "podman",
] as const;
const noOverride = "No override";
const adminOnly = "Only site administrators can change this";
const unsafeValue = "Exceeds safe precision";
const selectClass =
  "tw:h-9 tw:w-full tw:min-w-0 tw:rounded-md tw:border tw:border-input tw:bg-background tw:px-2 tw:text-sm tw:text-foreground tw:focus-visible:outline-2 tw:focus-visible:outline-offset-1 tw:focus-visible:outline-focus tw:disabled:opacity-50";

export function ResourcePolicyEditor(target: ResourcePolicyTarget) {
  const session = useSession();
  const login = session.isError ? null : (session.data?.user?.login ?? null);
  return (
    <PolicyEditor
      key={JSON.stringify([target.project, target.pkg, login])}
      target={target}
      login={login}
    />
  );
}

function PolicyEditor({
  target,
  login,
}: {
  target: ResourcePolicyTarget;
  login: string | null;
}) {
  const heading = useId();
  const packageScope = target.pkg !== undefined;
  const title = packageScope ? "Resource limits" : "Resource policy";
  const source = useQuery(resourcePolicyOptions(target, login));
  const permissions = source.data?.body.permissions;
  const mayEdit = login !== null && !source.error && permissions?.edit === true;
  const save = useReplaceResourcePolicy<ResourcePolicyDraft>(
    target,
    login,
    (draft) =>
      serializeResourcePolicy(draft, permissions?.admin_fields === true),
    (document) => document,
  );

  return (
    <section aria-labelledby={heading} className="tw:grid tw:min-w-0 tw:gap-3">
      <h2 id={heading} className="tw:m-0 tw:text-lg tw:font-semibold">
        {title}
      </h2>
      <p className="tw:m-0 tw:max-w-prose tw:text-sm tw:text-muted-foreground">
        {packageScope
          ? "Compare this package’s overrides, the project policy, and the limits in effect."
          : "Compare this project’s overrides with the policy in effect."}
      </p>
      <AssignmentEditor<ResourcePolicyDraft>
        title={title}
        source={source}
        save={save}
        mayEdit={mayEdit}
        refreshPermissions={async () => {
          const latest = await source.refetch({ cancelRefetch: false });
          return latest.isSuccess
            ? latest.data.body.permissions.edit
            : undefined;
        }}
      >
        {(draft, update) => (
          <PolicyFields
            packageScope={packageScope}
            draft={draft}
            update={update}
            login={login}
            mayEdit={mayEdit}
            permissions={permissions ?? draft.permissions}
          />
        )}
      </AssignmentEditor>
    </section>
  );
}

function PolicyFields({
  packageScope,
  draft,
  update,
  login,
  mayEdit,
  permissions,
}: {
  packageScope: boolean;
  draft: ResourcePolicyDraft;
  update?: Update;
  login: string | null;
  mayEdit: boolean;
  permissions: Permissions;
}) {
  const id = useId();
  const editing = update !== undefined;
  const options = useQuery(resourceOptions(login, editing && mayEdit));
  const { policy, project_policy: project, effective, changes } = draft;
  const unsafe = unsafeResourceLimit(policy);
  const poolOptions = options.data?.worker_pools;
  const capabilities = policy?.capabilities ?? [];
  const selectedCapabilities = changes?.capabilities ?? capabilities;
  const capabilityOptions = editing
    ? new Set([
        ...capabilities,
        ...selectedCapabilities,
        ...(options.data?.capabilities ?? []),
      ])
    : undefined;
  const pool =
    permissions.admin_fields && changes?.worker_pool !== undefined
      ? changes.worker_pool
      : policy?.worker_pool;
  const workerPools = editing
    ? [
        ...new Set([
          ...(pool ? [pool] : []),
          ...(policy?.worker_pool ? [policy.worker_pool] : []),
          ...(permissions.admin_fields ? (poolOptions ?? []) : []),
        ]),
      ].sort(compareOptionLabels)
    : [];
  const executionProvider =
    changes?.execution_provider === undefined
      ? policy?.execution_provider
      : changes.execution_provider;

  function set<K extends keyof Changes>(field: K, value: Changes[K]) {
    update?.((body) => ({
      ...body,
      changes: { ...body.changes, [field]: value },
    }));
  }

  function numericRow(field: NumericLimit) {
    const { label } = numericLimits[field];
    const locked = field !== "max_jobs" && !permissions.admin_fields;
    const value = policy?.[field];
    const original = formatResourceLimit(field, value);
    const exceedsPrecision = value != null && original === "";
    const text = (locked ? undefined : changes?.[field]) ?? original;
    const help = locked ? adminOnly : undefined;
    const inputId = `${id}-${field}`;
    return (
      <PolicyRow
        label={label}
        inputId={editing ? inputId : undefined}
        storedValue={value == null ? noOverride : original || unsafeValue}
        projectValue={
          packageScope
            ? showNumeric(field, project?.[field], noOverride)
            : undefined
        }
        effectiveValue={showNumeric(field, effective[field], noData)}
        help={editing ? help : undefined}
        control={
          editing && (
            <Input
              id={inputId}
              type="text"
              inputMode={field === "max_jobs" ? "numeric" : "decimal"}
              placeholder="Inherit"
              disabled={locked || exceedsPrecision}
              aria-describedby={help ? `${inputId}-help` : `${id}-numeric-help`}
              value={exceedsPrecision ? unsafeValue : text}
              onChange={(event) => set(field, event.currentTarget.value)}
            />
          )
        }
      />
    );
  }

  const executionProviderHelp = executionProviderChoices.some(
    (value) => !permissions.allowed_execution_providers.includes(value),
  )
    ? executionProviderRestriction
    : undefined;
  const poolHelp = !permissions.admin_fields ? adminOnly : undefined;

  return (
    <>
      {unsafe && (
        <p className="tw:m-0 tw:rounded-md tw:border tw:border-border tw:bg-muted tw:p-3 tw:text-sm">
          {numericLimits[unsafe].label} has a stored value too large to save
          safely in the web UI.
        </p>
      )}
      {editing && (
        <p
          id={`${id}-numeric-help`}
          className="tw:m-0 tw:max-w-prose tw:text-sm tw:text-muted-foreground"
        >
          Leave a numeric field blank to inherit. Caps round to the nearest
          millicore or byte.
        </p>
      )}
      {editing && mayEdit && options.isPending && (
        <p className="tw:m-0 tw:text-sm tw:text-muted-foreground" role="status">
          Loading resource options…
        </p>
      )}
      {editing && mayEdit && options.isError && (
        <div
          className="tw:flex tw:flex-wrap tw:items-center tw:gap-2"
          role="alert"
        >
          <span className="tw:text-sm">
            Could not load worker pool and capability options.
          </span>
          <Button
            type="button"
            variant="outline"
            disabled={options.isFetching}
            onClick={() => void options.refetch()}
          >
            Retry loading resource options
          </Button>
        </div>
      )}
      <div className="tw:divide-y tw:divide-border tw:rounded-lg tw:border tw:border-border tw:bg-card">
        <PolicyRow
          label="Execution provider"
          inputId={editing ? `${id}-execution-provider` : undefined}
          storedValue={
            policy?.execution_provider
              ? executionProviderLabels[policy.execution_provider]
              : noOverride
          }
          projectValue={
            packageScope
              ? project?.execution_provider
                ? executionProviderLabels[project.execution_provider]
                : noOverride
              : undefined
          }
          effectiveValue={executionProviderLabels[effective.execution_provider]}
          help={editing ? executionProviderHelp : undefined}
          control={
            editing && (
              <select
                className={selectClass}
                id={`${id}-execution-provider`}
                aria-describedby={
                  executionProviderHelp
                    ? `${id}-execution-provider-help`
                    : undefined
                }
                value={executionProvider ?? ""}
                onChange={(event) => {
                  const value = executionProviderChoices.find(
                    (choice) => (choice ?? "") === event.currentTarget.value,
                  );
                  if (value !== undefined) set("execution_provider", value);
                }}
              >
                {executionProviderChoices.map((value) => (
                  <option
                    key={value ?? ""}
                    value={value ?? ""}
                    disabled={
                      !permissions.allowed_execution_providers.includes(value)
                    }
                  >
                    {value ? executionProviderLabels[value] : "Inherit"}
                  </option>
                ))}
              </select>
            )
          }
        />
        {numericRow("max_jobs")}
        <PolicyRow
          label="Worker pool"
          inputId={editing ? `${id}-pool` : undefined}
          storedValue={policy?.worker_pool ?? noOverride}
          projectValue={
            packageScope ? (project?.worker_pool ?? noOverride) : undefined
          }
          effectiveValue={effective.worker_pool ?? noData}
          help={editing ? poolHelp : undefined}
          control={
            editing && (
              <select
                className={selectClass}
                id={`${id}-pool`}
                aria-describedby={poolHelp ? `${id}-pool-help` : undefined}
                value={pool ?? ""}
                disabled={!permissions.admin_fields || !poolOptions}
                onChange={(event) =>
                  set("worker_pool", event.currentTarget.value || null)
                }
              >
                <option value="">Inherit</option>
                {workerPools.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            )
          }
        />
        {numericRow("cap_cpu")}
        {numericRow("cap_memory")}
        {numericRow("cap_disk")}
        <PolicyRow
          label="Required capabilities"
          storedValue={capabilities.join(", ") || "None"}
          projectValue={
            packageScope
              ? project?.capabilities?.join(", ") || "None"
              : undefined
          }
          effectiveValue={effective.capabilities.join(", ") || "None"}
          control={
            update &&
            capabilityOptions &&
            capabilityOptions.size > 0 && (
              <fieldset
                className="tw:m-0 tw:grid tw:min-w-0 tw:gap-1 tw:border-0 tw:p-0"
                disabled={!options.data}
              >
                <legend className="tw:sr-only">Required capabilities</legend>
                {[...capabilityOptions]
                  .sort(compareOptionLabels)
                  .map((name) => (
                    <label
                      key={name}
                      className="tw:flex tw:min-w-0 tw:items-start tw:gap-2"
                    >
                      <input
                        type="checkbox"
                        checked={selectedCapabilities.includes(name)}
                        onChange={(event) => {
                          const checked = event.currentTarget.checked;
                          update((body) => {
                            const selected =
                              body.changes?.capabilities ?? capabilities;
                            return {
                              ...body,
                              changes: {
                                ...body.changes,
                                capabilities: checked
                                  ? [...selected, name]
                                  : selected.filter((item) => item !== name),
                              },
                            };
                          });
                        }}
                      />
                      <span className="tw:wrap-anywhere">{name}</span>
                    </label>
                  ))}
              </fieldset>
            )
          }
        />
      </div>
    </>
  );
}

function showNumeric(
  field: NumericLimit,
  value: number | null | undefined,
  absent: string,
) {
  if (value == null) return absent;
  return formatResourceLimit(field, value) || unsafeValue;
}

function PolicyRow({
  label,
  inputId,
  storedValue,
  projectValue,
  effectiveValue,
  control,
  help,
}: {
  label: string;
  inputId?: string;
  storedValue: string;
  projectValue?: string;
  effectiveValue: string;
  control?: ReactNode;
  help?: string;
}) {
  return (
    <div className="tw:grid tw:min-w-0 tw:gap-2 tw:p-3">
      <h3 className="tw:m-0 tw:text-sm tw:font-semibold">
        {inputId ? <label htmlFor={inputId}>{label}</label> : label}
      </h3>
      <dl
        className={`tw:m-0 tw:grid tw:min-w-0 tw:grid-cols-2 tw:gap-x-4 tw:gap-y-2 tw:text-sm ${projectValue !== undefined ? "tw:sm:grid-cols-3" : ""}`}
      >
        <div
          className={
            projectValue !== undefined
              ? "tw:col-span-2 tw:min-w-0 tw:sm:col-span-1"
              : "tw:min-w-0"
          }
        >
          <dt className="tw:text-muted-foreground">
            {projectValue !== undefined ? "Package" : "Project policy"}
          </dt>
          <dd className="tw:m-0 tw:wrap-anywhere">{control || storedValue}</dd>
          {help && (
            <dd
              id={`${inputId}-help`}
              className="tw:mt-1 tw:ml-0 tw:text-xs tw:text-muted-foreground"
            >
              {help}
            </dd>
          )}
        </div>
        {projectValue !== undefined && (
          <div className="tw:min-w-0">
            <dt className="tw:text-muted-foreground">Project</dt>
            <dd className="tw:m-0 tw:wrap-anywhere">{projectValue}</dd>
          </div>
        )}
        <div className="tw:min-w-0">
          <dt className="tw:text-muted-foreground">Effective</dt>
          <dd className="tw:m-0 tw:wrap-anywhere">{effectiveValue}</dd>
        </div>
      </dl>
    </div>
  );
}
