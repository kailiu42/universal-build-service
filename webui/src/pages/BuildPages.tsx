import { useInfiniteQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { ArrowRight, FolderGit2, Layers3 } from "lucide-react";
import { useEffect } from "react";
import { projectsOptions } from "../api/queries/projects";
import { Button, buttonVariants } from "../components/ui/button";
import { Card } from "../components/ui/card";
import "./core.css";

export function HomePage() {
  const projects = useInfiniteQuery(projectsOptions());
  const items = projects.data?.pages[0]?.items;

  useEffect(() => {
    document.title = "Welcome to UBS – UBS";
  }, []);

  return (
    <div className="core-page core-dashboard">
      <header className="core-dashboard-intro">
        <div aria-hidden="true" className="core-dashboard-mark">
          <Layers3 />
        </div>
        <h1 className="core-dashboard-title">
          <span>Welcome</span> <span>to</span>{" "}
          <span>
            <span className="core-dashboard-initial">U</span>niversal
          </span>{" "}
          <span>
            <span className="core-dashboard-initial">B</span>uild
          </span>{" "}
          <span>
            <span className="core-dashboard-initial">S</span>ervice
          </span>
        </h1>
        <p className="core-muted">
          Build and distribute software packages across Linux distributions.
          Start with a project to find its packages, build results, and logs.
        </p>
        <Link to="/project" data-slot="button" className={buttonVariants()}>
          Browse Projects{" "}
          <ArrowRight aria-hidden="true" data-icon="inline-end" />
        </Link>
      </header>
      <section aria-labelledby="dashboard-projects">
        <div className="core-header core-dashboard-projects">
          <h2 id="dashboard-projects">Public Projects</h2>
          {items && (
            <span className="core-dashboard-count">
              {items.length} on the first page
            </span>
          )}
        </div>
        {projects.isPending ? (
          <p className="core-muted" role="status">
            Loading projects…
          </p>
        ) : !items ? (
          <div className="core-toolbar">
            <p className="core-error" role="alert">
              Could not load projects.
            </p>
            <Button
              variant="outline"
              disabled={projects.isFetching}
              onClick={() => void projects.refetch()}
            >
              {projects.isFetching ? "Retrying…" : "Retry"}
            </Button>
          </div>
        ) : items.length === 0 ? (
          <p className="core-panel core-dashboard-empty core-muted">
            No public projects are available.
          </p>
        ) : (
          <ul className="core-dashboard-grid">
            {items.slice(0, 6).map(({ name, title }) => (
              <li key={name}>
                <Card className="core-dashboard-card">
                  <Link to="/project/show/$project" params={{ project: name }}>
                    <FolderGit2 aria-hidden="true" />
                    <span>
                      <strong>{name}</strong>
                      {title && <span className="core-muted">{title}</span>}
                    </span>
                    <ArrowRight aria-hidden="true" />
                  </Link>
                </Card>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
