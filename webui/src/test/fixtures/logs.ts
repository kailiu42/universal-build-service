import type { Schema } from "../../api/client";

const text = Array.from(
  { length: 200 },
  (_, i) => `Compiling file ${i}\n`,
).join("");
const start = 8192;

export const liveLog = {
  attempt: 1,
  state: "live",
  start_offset: start,
  end_offset: start + text.length,
  text,
  truncated_before: true,
  job: {
    code: "building",
    details: null,
    worker: "builder-1",
    started_at: 1_700_000_000,
  },
} satisfies Schema["BuildLog"];

// Native RPM log excerpt using Label::start / Span::finish records from
// ubs-worker/src/executor/log.rs and ubs-builder/src/{runtime,runtime/rpm}.rs.
const banner =
  "========================================================================";
const phases = [
  [
    '[ubs-phase] event=start phase=inputs_fetch source=ubs-worker format=rpm provider=kvm msg="Resolve, fetch and stage build inputs"',
    "Fetching hello.spec",
    "[ubs-phase] event=end phase=inputs_fetch source=ubs-worker format=rpm provider=kvm status=ok duration_ms=82",
  ],
  [
    '[ubs-phase] event=start phase=provider_prepare source=ubs-worker format=rpm provider=kvm msg="Start the build provider and wait for the runner"',
    "Waiting for the builder",
    "[ubs-phase] event=end phase=provider_prepare source=ubs-worker format=rpm provider=kvm status=ok duration_ms=1064",
  ],
  [
    '[ubs-phase] event=start phase=buildroot_init source=ubs-builder format=rpm msg="Prepare RPM build environment"',
    "Installing build dependencies",
    "[ubs-phase] event=end phase=buildroot_init source=ubs-builder format=rpm status=ok duration_ms=252",
  ],
  [
    '[ubs-phase] event=start phase=package_build source=rpmbuild format=rpm command="rpmbuild" msg="Build RPM packages"',
    "error: RPM build failed",
    "[ubs-phase] event=end phase=package_build source=rpmbuild format=rpm status=failed duration_ms=42 exit_code=7",
  ],
  [
    '[ubs-phase] event=start phase=artifacts_collect source=ubs-worker format=rpm provider=kvm msg="Verify and stage result files on the worker"',
    "Collecting build results",
    "[ubs-phase] event=end phase=artifacts_collect source=ubs-worker format=rpm provider=kvm status=ok duration_ms=18",
  ],
];

const phasedText =
  "Starting build\n" +
  phases
    .map(
      ([start, output, end], index) =>
        `${index === 1 ? "Worker selected\n" : ""}\n${banner}\n${start}\n${banner}\n${output}\n${end}\n`,
    )
    .join("");

export const phasedLog = {
  ...liveLog,
  start_offset: 0,
  end_offset: new TextEncoder().encode(phasedText).length,
  text: phasedText,
  truncated_before: false,
} satisfies Schema["BuildLog"];
