import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { configurationOptions } from "../api/queries/instance";

const REPO_URL = (
  (import.meta.env.VITE_UBS_REPO_URL as string | undefined) || ""
).replace(/\/+$/, "");

function ConfiguredInstanceName() {
  const configuration = useQuery(configurationOptions());
  return (
    <strong>
      {(configuration.isSuccess && configuration.data.name.trim()) || "UBS"}
    </strong>
  );
}

export function Footer({ isAdmin }: { isAdmin: boolean }) {
  return (
    <footer id="footer">
      <nav
        className="shell-container shell-footer-links"
        aria-label="Site information"
      >
        {isAdmin ? <ConfiguredInstanceName /> : <strong>UBS</strong>}
        <Link to="/about">About</Link>
        <Link to="/docs">Documentation</Link>
        <Link to="/api-docs">API</Link>
        {REPO_URL && (
          <>
            <a href={REPO_URL} target="_blank" rel="noopener noreferrer">
              GitHub
            </a>
            <a
              href={`${REPO_URL}/issues`}
              target="_blank"
              rel="noopener noreferrer"
            >
              Issues
            </a>
          </>
        )}
      </nav>
    </footer>
  );
}
