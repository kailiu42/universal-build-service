import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { PageHeading } from "./PageHeading";

const REPO_URL = (
  (import.meta.env.VITE_UBS_REPO_URL as string | undefined) || ""
).replace(/\/+$/, "");

function SiteInfoPage({
  title,
  children,
}: {
  title: string;
  children: ReactNode;
}) {
  return (
    <article className="core-page tw:max-w-[72ch] tw:[&_.body-link]:font-semibold">
      <header className="core-header">
        <PageHeading title={title} />
      </header>
      {children}
    </article>
  );
}

export function AboutPage() {
  return (
    <SiteInfoPage title="About">
      <section>
        <h2 className="tw:mt-0">What UBS does</h2>
        <p>
          UBS (Universal Build Service) is an open-source Rust build service. It
          organizes sources and build settings into projects and packages.
          Workers build packages for the repositories and architectures
          configured by a project, so maintainers can track results across
          targets without running each build locally.
        </p>
        <p>
          Browse{" "}
          <Link className="body-link" to="/project">
            Projects
          </Link>{" "}
          for source files and settings, or use{" "}
          <Link className="body-link" to="/monitor">
            Monitor
          </Link>{" "}
          to follow a project's builds.
        </p>
      </section>
    </SiteInfoPage>
  );
}

export function DocsPage() {
  return (
    <SiteInfoPage title="Documentation">
      <section>
        <h2 className="tw:mt-0">From source to build result</h2>
        <ol className="tw:list-decimal tw:space-y-2 tw:ps-6">
          <li>
            Open or create a project in{" "}
            <Link className="body-link" to="/project">
              Projects
            </Link>
            . Maintainers can configure build targets under Repositories.
          </li>
          <li>
            Open or create a package and commit its sources and packaging
            instructions. For an RPM build, that usually includes a spec file.
          </li>
          <li>
            Open the project's{" "}
            <Link className="body-link" to="/monitor">
              Monitor
            </Link>{" "}
            to see whether the build is queued, running, completed, or blocked.
            Use the build log to diagnose failures and Binaries to find build
            output.
          </li>
        </ol>
        <p>
          Sign in to make changes. Your project and package roles determine
          which sources, builds, and downloads you can access.
        </p>
      </section>
      <section>
        <h2 className="tw:mt-0">Build your first RPM</h2>
        <p>
          Follow the{" "}
          {REPO_URL ? (
            <a
              className="body-link"
              href={`${REPO_URL}/blob/main/docs/quickstart.md`}
              target="_blank"
              rel="noopener noreferrer"
            >
              UBS quickstart
            </a>
          ) : (
            "UBS quickstart"
          )}{" "}
          to start a local instance, build a sample package, and install it. For
          clients and automation, see{" "}
          <Link className="body-link" to="/api-docs">
            API Documentation
          </Link>
          .
        </p>
      </section>
    </SiteInfoPage>
  );
}

export function ApiDocsPage() {
  return (
    <SiteInfoPage title="API Documentation">
      <section>
        <h2 className="tw:mt-0">XML API</h2>
        <p>
          Use the instance's API origin for <code>osc</code> and other
          OBS-compatible clients. In a split-host deployment it is separate from
          the Web UI: for example, <code>api.ubs.localhost:8443</code> serves
          the XML API while <code>build.ubs.localhost:8443</code> serves the
          browser interface. Use the addresses provided by your instance
          administrator.
        </p>
      </section>
      <section>
        <h2 className="tw:mt-0">Browser UI API</h2>
        <p>
          The Web UI calls the JSON API under <code>/ui-api/v1/</code> on the
          Web origin. Signed-in browser requests use a session. This API is
          separate from the XML API and is not a <code>ubsc</code> endpoint. See
          the{" "}
          {REPO_URL ? (
            <a
              className="body-link"
              href={`${REPO_URL}/blob/main/webui/openapi/ui-api-v1.json`}
              target="_blank"
              rel="noopener noreferrer"
            >
              browser API specification
            </a>
          ) : (
            "browser API specification"
          )}{" "}
          for request and response details.
        </p>
      </section>
      <section>
        <h2 className="tw:mt-0">Model Context Protocol (MCP)</h2>
        <p>
          MCP is optional and disabled by default. If your administrator has
          enabled it, connect your client to the configured MCP host, not the
          Web or XML API host. Use the published read-only or read/write
          endpoint and an OIDC token issued for that endpoint. Read-only clients
          cannot make changes, and a read/write token does not grant access
          beyond the caller's UBS permissions.
        </p>
        {REPO_URL && (
          <p>
            <a
              className="body-link"
              href={`${REPO_URL}/blob/main/deploy/helm/ubs/README.md#mcp`}
              target="_blank"
              rel="noopener noreferrer"
            >
              MCP deployment and configuration
            </a>
          </p>
        )}
      </section>
    </SiteInfoPage>
  );
}
