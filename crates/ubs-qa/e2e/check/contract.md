# RFC-0009 contract slice

Run only on the reviewed disposable lab, with dedicated test users and
projects. The collector makes real metadata writes, including lock/unlock,
and leaves fixtures behind for inspection. Start each run from fresh fixtures
or a restored lab snapshot. The contract slice never provisions an instance
or writes PostgreSQL directly.

## Setup and capture

1. Use an isolated PostgreSQL database and the current UBS deployment with
   its default Check behavior. Export OpenAPI from the exact deployed API
   build with `ubs-api openapi --output ...`.
2. The collector creates `<PREFIX>-vector-<id>` for each persisted policy
   vector, plus `<PREFIX>-edits`, each with `probe`. It uses the privileged API
   token to create these, install repository/architecture definitions, and
   lock or unlock metadata. Use a fresh prefix and keep the live scheduler
   running for both `x86_64` and `aarch64`, able to enqueue an ordinary RPM
   package with no recipe dependencies. Retain the newly scheduled PostgreSQL
   jobs through capture; the checks need neither build completion nor an
   actual worker for these vector jobs. Supply three existing browser
   accounts: `ACTOR` (normal maintainer, not admin), `EDITOR` (admin so it can
   concurrently edit both scopes), and `READER` (ordinary unrelated user,
   assigned `reader` by the test). Configure `ubsc` and its `oscrc` for
   the same API, with a maintainer login and the lab's trusted CA.
3. Prepare two different Yocto composition projects, both writable by
   `ACTOR`, with **settled current plans** containing the same recipe in the
   same configured Layer (not the implicit bundled core). Start with empty
   project flags in both compositions. Supply the real Layer metadata package
   reference; read-only SQL traces each plan unit through its recorded layer
   snapshot to the owning Layer. Keep these plans stable during capture.
4. For `browser.mjs`, provision a separate project with a real repository
   target and two real packages. Start all three without explicit flags and
   with both packages writable through the deployed Web UI. Provide a
   Playwright storage state for a real lab session that can also read each
   fresh vector project and package, and Chromium installed
   for the workspace's `@playwright/test`. Use names made of letters, digits,
   dots, hyphens, or underscores for the browser fixture. The script uses
   keyboard controls on the actual application, not mocked routes. Keep
   credential and storage-state files in the lab, outside the run archive.

Environment variables all have prefix `UBS_QA_CONTRACT_`:

| Suffix | Input |
| --- | --- |
| `PREFIX` | Fresh test project prefix beginning `QA-Check-`; leave room for the vector name suffix |
| `API`, `WEB`, `MCP` | Bare HTTP(S) origins of the isolated services |
| `CA` | Optional PEM CA bundle for Python HTTPS; browser and `ubsc` separately need trust configured |
| `TOKEN` | Admin UBS HTTP Bearer token for source XML setup/read/lock |
| `PSQL` | Absolute path to `psql` or a lab forwarder accepting its arguments and SQL on stdin; connect using `PG*`/private passfile and a read-only user |
| `OPENAPI` | Exact deployment's exported UI OpenAPI JSON file |
| `MCP_RO_TOKEN`, `MCP_RW_TOKEN` | Valid lab tokens for their respective surfaces with matching identity privileges, so both see the same read inventory |
| `ACTOR_COOKIE`, `EDITOR_COOKIE`, `READER_COOKIE` | Browser Cookie header values, not JSON; collector reads the active CSRF token via `/ui-api/v1/session` |
| `UBSC`, `OSCRC` | Paths to the deployed-version `ubsc` and its private `oscrc` |
| `COMPOSITION_A`, `COMPOSITION_B`, `PLAN_RECIPE`, `LAYER`, `LAYER_PACKAGE` | Preprovisioned names from step 3; `PLAN_RECIPE` is the base name of the recipe's unit IDs |

`check live` runs the checked-in `contract-run.py` with the
run directory. Supply settings from the table in the private lab environment.
The driver runs `browser.mjs` using `LAB/browser-config.json`, writes its
capture to a private temporary file, and invokes `contract/collect.py RUN`.
The collector launches the read-only browser vector pass after creating the
vector fixtures. It also starts a temporary loopback HTTP listener for the
raw `ubsc` evaluator cases; no live credentials are used for those requests.

`browser-config.json` contains `base_url`, `storage_state`, `project`,
`package`, `other_package`, `repo`, and `arch`. `storage_state` is the
path to the private Playwright state file. To run the checked-in driver
directly in the reviewed lab, pass `UBS_QA_CHECK_LAB=LAB` (absolute path)
and a fresh run directory as its sole argument. Missing captures do not
pass replay.

## Replay evidence

`contract.json` contains:

- `vectors`, in `contract/rules.txt` order: project/package snapshots,
  baseline reply, `ubsc flag check` process result, and browser-rendered
  Check value and source in both views for each vector ID and target. Each
  project has its own initial source revision. The collector observes the
  source HEAD and the exact frozen `build_jobs.buildinfo` row on the target,
  with a job ID above the high-water mark recorded immediately before
  uploading `probe.spec`. Replay checks both revision and digest and expects
  the explicit frozen policy bit, not the live buildinfo preview. Both
  directions of competing specificity and the reverse declaration orders
  use the fixed expectations in `rules.txt`, not a production resolver.
- `raw_conflicts`: the XML response fixtures that intentionally contain
  duplicate Check rules, observed loopback GETs, the exact target, and the
  real `ubsc flag check` process result.
- `edits`, ordered project then package: canonical roles and flags, stale
  and current validators, paired reply/after snapshots for each rejected
  update, a conditional no-op and conditional Check deletion on the
  standard `/flags` resource, unconditional XML deletion, and
  `ubsc flag ... --set` / `ubsc meta` output.
- `combo`: distinct composition names, current plan origins, standard project
  `_meta` and `/flags` writes, Layer metadata before/after, both compositions'
  XML/JSON/PG snapshots at each write boundary, and stale and missing-validator
  responses.
- `browser`: deployed project/package projections, keyboard interaction,
  network requests and raw baseline/metadata reads. Browser confirms a
  changed inherited baseline before writing and verifies focus and draft
  behavior through conflict reload.
- `openapi`, `mcp_ro`, and `mcp_rw`: current OpenAPI JSON and paginated MCP
  tool descriptors per audience. Replay checks the current flag operation
  IDs, enum, conditional write header and responses, and baseline schema, plus
  MCP read-schema parity, read/write separation, and conditional flag-write
  schemas.

A reply carries HTTP `status`, `etag`, `content_type`, and unmodified
text `body`; a snapshot contains `xml`, `flags`, and `pg` rows containing
`position` and `rule`. Only response headers required by replay are
archived; credentials, request headers carrying auth, CSRF tokens, and
browser storage state are not archived.
Review the run's access and publication policy before sharing lab evidence.

For duplicate exact-scope rules, the two live XML replacement orders are
required to fail atomically and PostgreSQL enforces scope uniqueness. This
rejection is not an evaluation test. The loopback responses exercise the
real `ubsc` XML reader and Check resolver directly: the handwritten expectation
is that disable wins in either order at both project and package level.
There is no supported live input path for a persisted duplicate Check scope,
so this does **not** establish scheduler or browser behavior on malformed
persisted rows.
