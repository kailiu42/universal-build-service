import type { ReactNode } from "react";
import {
  BuildStatusDetails,
  useInlineBuildDetails,
} from "./BuildStatusDetails";

export function InlineBuildDetails({
  rowKey,
  wrap,
}: {
  rowKey: string;
  wrap: (content: ReactNode) => ReactNode;
}) {
  const details = useInlineBuildDetails(rowKey);
  if (!details) return null;
  const { package: pkg, repository, arch } = details.active.selection;

  return wrap(
    <BuildStatusDetails key={rowKey} {...details}>
      {(diagnostics) => (
        <div
          className="build-detail-diagnostics"
          key={JSON.stringify([pkg, repository, arch])}
        >
          {diagnostics}
        </div>
      )}
    </BuildStatusDetails>,
  );
}
