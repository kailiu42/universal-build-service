import { ResourcePolicyEditor } from "../../resources/ResourcePolicyEditor";

export function ResourcePolicyPage({ project }: { project: string }) {
  return <ResourcePolicyEditor project={project} />;
}
