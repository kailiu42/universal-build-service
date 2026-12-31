import { useSuspenseQuery } from "@tanstack/react-query";
import { useBlocker, useParams } from "@tanstack/react-router";
import { useCallback, useState } from "react";
import { packageOptions } from "../../api/queries/packages";
import { projectOptions } from "../../api/queries/projects";
import { FlagMatrix } from "../project/FlagMatrix";

export function PackageFlagsPage() {
  const { project, package: packageName } = useParams({
    from: "/package/flags/$project/$package",
  });
  const { data: parent } = useSuspenseQuery(projectOptions(project));
  const source = useSuspenseQuery(packageOptions(project, packageName));
  const [editing, setEditing] = useState(false);
  const [blocked, setBlocked] = useState(false);
  const onEditingChange = useCallback((active: boolean) => {
    setEditing(active);
    if (!active) setBlocked(false);
  }, []);
  useBlocker({
    disabled: !editing,
    shouldBlockFn: ({ current, next }) => {
      if (current.pathname === next.pathname) return false;
      setBlocked(true);
      return true;
    },
  });

  return (
    <>
      {blocked && (
        <p role="status">
          Save or cancel your flag edits before switching packages.
        </p>
      )}
      <FlagMatrix
        key={JSON.stringify([project, packageName])}
        project={project}
        packageName={packageName}
        repositories={parent.repositories}
        showCheck
        mayEdit={!source.isRefetchError && source.data.permissions.edit_meta}
        refreshPermissions={async () => {
          const latest = await source.refetch();
          return latest.isSuccess
            ? latest.data.permissions.edit_meta
            : undefined;
        }}
        onEditingChange={onEditingChange}
      />
    </>
  );
}
