import { sourcePackageName } from "../../build/sourcePackage";
import { ResourcePolicyEditor } from "../../resources/ResourcePolicyEditor";

export function ResourceLimits({
  project,
  pkg,
}: {
  project: string;
  pkg: string;
}) {
  return (
    <ResourcePolicyEditor project={project} pkg={sourcePackageName(pkg)} />
  );
}
