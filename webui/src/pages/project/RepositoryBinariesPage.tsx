import { useSuspenseQuery } from "@tanstack/react-query";
import { useNavigate, useParams, useSearch } from "@tanstack/react-router";
import {
  fetchRepositoryBinary,
  repositoryBinariesOptions,
} from "../../api/queries/binaries";
import { BinaryBrowser } from "../../build/BinaryBrowser";
import { BinaryTargetSection } from "../../build/BinaryTargetSection";

const from = "/repositories/$project/$repository/$arch/binaries";

export function RepositoryBinariesPage() {
  const target = useParams({ from });
  const { q } = useSearch({ from });
  const navigate = useNavigate({ from });
  const options = repositoryBinariesOptions(target);
  const { data: binaries } = useSuspenseQuery(options);

  return (
    <BinaryTargetSection
      title="Repository Binaries"
      description="Browse and download binaries available in this repository."
      {...target}
    >
      <BinaryBrowser
        binaries={binaries}
        download={(filename) => fetchRepositoryBinary(target, filename)}
        caption="Repository binaries"
        emptyMessage="No binaries are available for this repository."
        scope={JSON.stringify(options.queryKey)}
        query={q ?? ""}
        onQueryChange={(value) =>
          void navigate({
            search: { q: value || undefined },
            replace: true,
            resetScroll: false,
          })
        }
      />
    </BinaryTargetSection>
  );
}
