import { useSuspenseQuery } from "@tanstack/react-query";
import { useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { binariesOptions, fetchBinary } from "../../api/queries/binaries";
import { BinaryBrowser } from "../../build/BinaryBrowser";
import { BinaryTargetSection } from "../../build/BinaryTargetSection";

const from = "/package/binaries/$project/$package/$repository/$arch";

export function BinariesPage() {
  const target = useParams({ from });
  const { q } = useSearch({ from });
  const navigate = useNavigate({ from });
  const options = binariesOptions(target);
  const { data: binaries } = useSuspenseQuery(options);

  return (
    <BinaryTargetSection
      title="Binaries"
      description="Download the files produced for this build target."
      {...target}
    >
      <BinaryBrowser
        binaries={binaries}
        download={(filename) => fetchBinary(target, filename)}
        caption="Build artifacts"
        emptyMessage="No binaries are available for this build target."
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
