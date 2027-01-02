import { queryOptions } from "@tanstack/react-query";
import { api, unwrap } from "../client";
import { keys } from "../keys";
import type { operations } from "../schema.gen";

type BinaryTarget = operations["listBuildBinaries"]["parameters"]["path"];
type RepositoryBinaryTarget =
  operations["listRepositoryBinaries"]["parameters"]["path"];

const binariesPath =
  "/ui-api/v1/projects/{project}/packages/{package}/repositories/{repository}/{arch}/binaries";
const repositoryBinariesPath =
  "/ui-api/v1/projects/{project}/repositories/{repository}/{arch}/binaries";

export function binariesOptions(path: BinaryTarget) {
  return queryOptions({
    queryKey: keys.binaries(
      path.project,
      path.package,
      path.repository,
      path.arch,
    ),
    async queryFn({ signal }) {
      return unwrap(await api.GET(binariesPath, { params: { path }, signal }));
    },
    staleTime: 30_000,
    retry: false,
  });
}

export function repositoryBinariesOptions(path: RepositoryBinaryTarget) {
  return queryOptions({
    queryKey: keys.repositoryBinaries(path.project, path.repository, path.arch),
    async queryFn({ signal }) {
      return unwrap(
        await api.GET(repositoryBinariesPath, { params: { path }, signal }),
      );
    },
    staleTime: 30_000,
    retry: false,
  });
}

function binaryBlob({ data, response }: { data?: Blob; response: Response }) {
  // Successful zero-byte responses bypass the client's parser.
  return data ?? response.blob();
}

export async function fetchBinary(path: BinaryTarget, filename: string) {
  return binaryBlob(
    await api.GET(`${binariesPath}/{filename}`, {
      params: { path: { ...path, filename } },
      parseAs: "blob",
    }),
  );
}

export async function fetchRepositoryBinary(
  path: RepositoryBinaryTarget,
  filename: string,
) {
  return binaryBlob(
    await api.GET(`${repositoryBinariesPath}/{filename}`, {
      params: { path: { ...path, filename } },
      parseAs: "blob",
    }),
  );
}
