import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { expect, test, vi } from "vitest";
import { queryClient, sessionPath, type Schema } from "../../api/client";
import { authenticated } from "../../test/fixtures";
import { problemResponse, server } from "../../test/server";
import { ResourcePolicyPage } from "./ResourcePolicyPage";

const bootstrap = "UBS:Bootstrap";
const leap = "openSUSE:Leap:16.0";
const policyPath = /\/ui-api\/v1\/projects\/[^/]+\/resource-policy$/;
const optionsPath = "/ui-api/v1/resource-options";
const firstTag = '"bootstrap-policy:1"';
const nextTag = '"bootstrap-policy:2"';
const leapTag = '"leap-policy:1"';
const gib = 2 ** 30;
const jobs = "Maximum jobs (-j)";
const cpu = "CPU cap (cores)";
const memory = "Memory cap (GiB)";
const disk = "Disk cap (GiB)";
const pool = "Worker pool";
const provider = "Execution provider";
const edit = { name: "Edit resource policy" };
const save = { name: "Save resource policy" };
const reload = { name: "Reload latest resource policy" };

type Document = Schema["ResourcePolicyDocument"];
type Policy = Schema["ResourcePolicyFields"];

const bootstrapPolicy = {
  execution_provider: "auto",
  worker_pool: "container",
  capabilities: ["network"],
  max_jobs: 4,
  cap_cpu: 1250,
  cap_memory: 2 * gib,
  cap_disk: 8 * gib,
} satisfies Policy;

const leapPolicy = {
  ...bootstrapPolicy,
  execution_provider: "kvm",
  worker_pool: "staging-primary",
  max_jobs: 9,
} satisfies Policy;

const adminPermissions = {
  edit: true,
  admin_fields: true,
  allowed_execution_providers: [
    null,
    "auto",
    "kvm",
    "podman",
    "k8s-userns",
    "k8s-kata",
  ],
} satisfies Document["permissions"];
const maintainerPermissions = {
  edit: true,
  admin_fields: false,
  allowed_execution_providers: adminPermissions.allowed_execution_providers,
} satisfies Document["permissions"];
const readerPermissions = {
  edit: false,
  admin_fields: false,
  allowed_execution_providers: [],
} satisfies Document["permissions"];

function response(
  policy: Policy | null = bootstrapPolicy,
  etag: string | null = firstTag,
  permissions: Document["permissions"] = adminPermissions,
  effective: Document["effective"] = {
    execution_provider: policy?.execution_provider ?? "auto",
    worker_pool: policy?.worker_pool ?? null,
    capabilities: policy?.capabilities ?? [],
    max_jobs: policy?.max_jobs ?? null,
    cap_cpu: policy?.cap_cpu ?? null,
    cap_memory: policy?.cap_memory ?? null,
    cap_disk: policy?.cap_disk ?? null,
  },
) {
  return HttpResponse.json(
    {
      policy,
      project_policy: null,
      effective,
      updated_at: null,
      updated_by: null,
      permissions,
    } satisfies Document,
    { headers: etag === null ? {} : { ETag: etag } },
  );
}

function watchWrites(reply: (body: Policy) => Response) {
  const writes = vi.fn();
  server.use(
    http.put(policyPath, async ({ request }) => {
      const body = (await request.json()) as Policy;
      writes(
        decodeURIComponent(new URL(request.url).pathname),
        body,
        request.headers.get("If-Match"),
        request.headers.get("X-CSRF-Token"),
      );
      return reply(body);
    }),
  );
  return writes;
}

function view(project: string) {
  return (
    <QueryClientProvider client={queryClient}>
      <ResourcePolicyPage project={project} />
    </QueryClientProvider>
  );
}

function open(isAdmin = true) {
  const optionsRequested = vi.fn();
  server.use(
    http.get(sessionPath, () =>
      HttpResponse.json({
        ...authenticated,
        user: { ...authenticated.user, is_admin: isAdmin },
      }),
    ),
    http.get(optionsPath, () => {
      optionsRequested();
      return HttpResponse.json({
        capabilities: ["network", "gpu"],
        ...(isAdmin && { worker_pools: ["container", "staging-primary"] }),
      });
    }),
  );
  return {
    ...render(view(bootstrap)),
    user: userEvent.setup(),
    optionsRequested,
  };
}

async function begin(user: UserEvent) {
  await user.click(await screen.findByRole("button", edit));
}

async function setText(user: UserEvent, label: string, value: string) {
  const input = screen.getByRole("textbox", { name: label });
  await user.clear(input);
  if (value) await user.type(input, value);
}

function writeArgs(project: string, body: Policy, etag = firstTag) {
  return [
    `/ui-api/v1/projects/${project}/resource-policy`,
    body,
    etag,
    authenticated.csrf_token,
  ];
}

test("shows the project and effective policy without requesting edit options for a reader", async () => {
  const read = vi.fn();
  server.use(
    http.get(policyPath, () => {
      read();
      return response(bootstrapPolicy, firstTag, readerPermissions);
    }),
  );
  const { optionsRequested } = open(false);
  expect(
    await screen.findByRole("heading", { name: "Resource policy" }),
  ).toBeVisible();
  expect(await screen.findByText(/read-only/i)).toBeVisible();
  expect(screen.getAllByText("Project policy")[0]).toBeVisible();
  expect(screen.getAllByText("Effective")[0]).toBeVisible();
  expect(
    screen.queryByText("Package", { exact: true }),
  ).not.toBeInTheDocument();
  expect(screen.getAllByText("Automatic (scheduler selects)")[0]).toBeVisible();
  expect(screen.getAllByText("container")[0]).toBeVisible();
  expect(screen.queryByRole("button", edit)).not.toBeInTheDocument();
  expect(read).toHaveBeenCalled();
  expect(optionsRequested).not.toHaveBeenCalled();
});

test("saves project overrides with the version and CSRF token, then displays the server policy", async () => {
  server.use(http.get(policyPath, () => response()));
  const writes = watchWrites((body) =>
    response({ ...body, max_jobs: 7 }, nextTag),
  );
  const { user, optionsRequested } = open();
  const editButton = await screen.findByRole("button", edit);
  expect(optionsRequested).not.toHaveBeenCalled();
  await user.click(editButton);
  await screen.findByRole("option", { name: "staging-primary" });
  expect(screen.getByRole("textbox", { name: cpu })).toHaveValue("1.25");
  expect(screen.getByRole("textbox", { name: memory })).toHaveValue("2");
  expect(screen.getByRole("textbox", { name: disk })).toHaveValue("8");
  await setText(user, jobs, "6");
  await setText(user, cpu, "2.375");
  await setText(user, memory, "1.5");
  await setText(user, disk, "12.25");
  await user.selectOptions(
    screen.getByRole("combobox", { name: pool }),
    "staging-primary",
  );
  await user.selectOptions(
    screen.getByRole("combobox", { name: provider }),
    "k8s-userns",
  );
  await user.click(screen.getByRole("checkbox", { name: "gpu" }));
  await user.click(screen.getByRole("button", save));
  expect(await screen.findByText(/resource policy saved/i)).toBeVisible();
  expect(writes).toHaveBeenCalledExactlyOnceWith(
    ...writeArgs(bootstrap, {
      execution_provider: "k8s-userns",
      worker_pool: "staging-primary",
      capabilities: ["network", "gpu"],
      max_jobs: 6,
      cap_cpu: 2375,
      cap_memory: 1.5 * gib,
      cap_disk: 12.25 * gib,
    }),
  );
  expect(screen.getAllByText("7")[0]).toBeVisible();
  expect(screen.getAllByText("staging-primary")[0]).toBeVisible();
  await begin(user);
  expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("7");
  await user.click(screen.getByRole("button", save));
  await screen.findByText(/resource policy saved/i);
  expect(writes).toHaveBeenNthCalledWith(
    2,
    ...writeArgs(
      bootstrap,
      {
        execution_provider: "k8s-userns",
        worker_pool: "staging-primary",
        capabilities: ["network", "gpu"],
        max_jobs: 7,
        cap_cpu: 2375,
        cap_memory: 1.5 * gib,
        cap_disk: 12.25 * gib,
      },
      nextTag,
    ),
  );
});

test("a maintainer can pin an automatic provider and change jobs without dropping admin overrides", async () => {
  server.use(
    http.get(policyPath, () =>
      response(bootstrapPolicy, firstTag, maintainerPermissions),
    ),
  );
  const writes = watchWrites((body) =>
    response(body, nextTag, {
      ...maintainerPermissions,
      allowed_execution_providers: ["kvm"],
    }),
  );
  const { user } = open(false);
  await begin(user);
  for (const name of [cpu, memory, disk]) {
    expect(screen.getByRole("textbox", { name })).toBeDisabled();
  }
  const workerPool = screen.getByRole("combobox", { name: pool });
  expect(workerPool).toBeDisabled();
  expect(workerPool).toHaveValue("container");
  const selector = screen.getByRole("combobox", { name: provider });
  expect(selector).toHaveValue("auto");
  const choices = within(selector).getAllByRole<HTMLOptionElement>("option");
  expect(choices.map((choice) => choice.value)).toEqual([
    "",
    "auto",
    "k8s-kata",
    "k8s-userns",
    "kvm",
    "podman",
  ]);
  for (const choice of choices) expect(choice).toBeEnabled();
  await user.selectOptions(selector, "kvm");
  await setText(user, jobs, "5");
  await user.click(screen.getByRole("button", save));
  await screen.findByText(/resource policy saved/i);
  expect(writes).toHaveBeenCalledExactlyOnceWith(
    ...writeArgs(bootstrap, {
      ...bootstrapPolicy,
      execution_provider: "kvm",
      max_jobs: 5,
    }),
  );
  await begin(user);
  const pinnedSelector = screen.getByRole("combobox", { name: provider });
  expect(pinnedSelector).toHaveValue("kvm");
  const options = within(pinnedSelector);
  expect(options.getByRole("option", { name: "Inherit" })).toBeDisabled();
  expect(
    options.getByRole("option", { name: "Automatic (scheduler selects)" }),
  ).toBeDisabled();
  expect(
    options.getByRole("option", { name: "Podman (container)" }),
  ).toBeDisabled();
  expect(pinnedSelector).toHaveAccessibleDescription(
    /requires a site administrator/i,
  );
});

test("clears every project override and displays inherited policy from a null response", async () => {
  server.use(http.get(policyPath, () => response()));
  const writes = watchWrites(() => response(null, nextTag));
  const { user } = open();
  await begin(user);
  await screen.findByRole("option", { name: "staging-primary" });
  await user.selectOptions(
    screen.getByRole("combobox", { name: provider }),
    "",
  );
  await user.selectOptions(screen.getByRole("combobox", { name: pool }), "");
  for (const label of [jobs, cpu, memory, disk]) await setText(user, label, "");
  await user.click(screen.getByRole("checkbox", { name: "network" }));
  await user.click(screen.getByRole("button", save));
  await screen.findByText(/resource policy saved/i);
  expect(writes).toHaveBeenCalledExactlyOnceWith(
    ...writeArgs(bootstrap, {
      execution_provider: null,
      worker_pool: null,
      capabilities: [],
      max_jobs: null,
      cap_cpu: null,
      cap_memory: null,
      cap_disk: null,
    }),
  );
  expect(screen.queryByText("container")).not.toBeInTheDocument();
  expect(screen.getAllByText("Automatic (scheduler selects)")).toHaveLength(1);
  await begin(user);
  expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("");
  expect(screen.getByRole("combobox", { name: pool })).toHaveValue("");
  expect(screen.getByRole("checkbox", { name: "network" })).not.toBeChecked();
});

test("refreshes write permissions after a 403 and prevents resubmission", async () => {
  let denied = false;
  server.use(
    http.get(policyPath, () =>
      response(
        bootstrapPolicy,
        firstTag,
        denied ? readerPermissions : adminPermissions,
      ),
    ),
  );
  const writes = watchWrites(() => {
    denied = true;
    return problemResponse({
      type: "about:blank",
      status: 403,
      code: "resource_policy_forbidden",
      title: "Resource policy update denied",
    });
  });
  const { user } = open();
  await begin(user);
  await setText(user, jobs, "8");
  await user.click(screen.getByRole("button", save));
  expect(await screen.findByRole("alert")).toBeVisible();
  expect(screen.queryByRole("button", save)).not.toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: jobs })).toBeDisabled();
  await user.click(
    screen.getByRole("button", { name: "Cancel resource policy edits" }),
  );
  expect(screen.queryByRole("button", edit)).not.toBeInTheDocument();
  expect(writes).toHaveBeenCalledOnce();
});

test.each([412, 428])(
  "a %i keeps the draft but requires reloading before saving",
  async (status) => {
    let newer = false;
    server.use(
      http.get(policyPath, () =>
        newer
          ? response({ ...bootstrapPolicy, max_jobs: 10 }, nextTag)
          : response(),
      ),
    );
    const writes = watchWrites((body) => {
      if (newer) return response(body, nextTag);
      newer = true;
      return problemResponse({
        type: "about:blank",
        status,
        code: status === 412 ? "precondition_failed" : "precondition_required",
        title: "Policy precondition failed",
      });
    });
    const { user } = open();
    await begin(user);
    await setText(user, jobs, "8");
    await user.click(screen.getByRole("button", save));
    const reloadButton = await screen.findByRole("button", reload);
    expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("8");
    expect(screen.getByRole("button", save)).toBeDisabled();
    await user.click(reloadButton);
    await begin(user);
    expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("10");
    await setText(user, jobs, "11");
    await user.click(screen.getByRole("button", save));
    await screen.findByText(/resource policy saved/i);
    expect(writes).toHaveBeenNthCalledWith(
      1,
      ...writeArgs(bootstrap, { ...bootstrapPolicy, max_jobs: 8 }),
    );
    expect(writes).toHaveBeenNthCalledWith(
      2,
      ...writeArgs(bootstrap, { ...bootstrapPolicy, max_jobs: 11 }, nextTag),
    );
  },
);

test.each([null, 'W/"weak"'])(
  "requires a strong ETag before starting an edit (%s)",
  async (etag) => {
    let strong = false;
    server.use(
      http.get(policyPath, () =>
        response(bootstrapPolicy, strong ? firstTag : etag),
      ),
    );
    const { user, optionsRequested } = open();
    const reloadButton = await screen.findByRole("button", reload);
    expect(screen.queryByRole("button", edit)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", save)).not.toBeInTheDocument();
    expect(optionsRequested).not.toHaveBeenCalled();
    strong = true;
    await user.click(reloadButton);
    expect(await screen.findByRole("button", edit)).toBeEnabled();
  },
);

test("switching projects discards the other project's draft and version", async () => {
  server.use(
    http.get(policyPath, ({ request }) =>
      decodeURIComponent(new URL(request.url).pathname).includes(`/${leap}/`)
        ? response(leapPolicy, leapTag)
        : response(),
    ),
  );
  const writes = watchWrites((body) => response(body, '"leap-policy:2"'));
  const { user, rerender } = open();
  await begin(user);
  await setText(user, jobs, "23");
  rerender(view(leap));
  expect(screen.queryByRole("button", save)).not.toBeInTheDocument();
  expect((await screen.findAllByText("staging-primary"))[0]).toBeVisible();
  await begin(user);
  expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("9");
  expect(screen.getByRole("combobox", { name: provider })).toHaveValue("kvm");
  await setText(user, jobs, "12");
  await user.click(screen.getByRole("button", save));
  await screen.findByText(/resource policy saved/i);
  expect(writes).toHaveBeenCalledExactlyOnceWith(
    ...writeArgs(leap, { ...leapPolicy, max_jobs: 12 }, leapTag),
  );
  rerender(view(bootstrap));
  await begin(user);
  expect(screen.getByRole("textbox", { name: jobs })).toHaveValue("4");
});
