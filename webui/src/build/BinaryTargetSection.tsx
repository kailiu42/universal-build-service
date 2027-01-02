import type { ReactNode } from "react";

export function BinaryTargetSection({
  title,
  description,
  repository,
  arch,
  children,
}: {
  title: string;
  description: string;
  repository: string;
  arch: string;
  children: ReactNode;
}) {
  return (
    <section className="tw:grid tw:min-w-0 tw:gap-4 tw:text-foreground">
      <header>
        <h2 className="tw:mb-1 tw:text-xl tw:font-semibold">{title}</h2>
        <p className="tw:mb-0 tw:text-sm tw:text-muted-foreground">
          {description}
        </p>
      </header>
      <dl className="tw:mb-0 tw:flex tw:flex-wrap tw:gap-x-10 tw:gap-y-3 tw:rounded-lg tw:border tw:border-border tw:bg-muted/50 tw:px-4 tw:py-3 tw:text-sm">
        <div className="tw:min-w-0">
          <dt className="tw:font-medium tw:text-muted-foreground">
            Repository
          </dt>
          <dd className="tw:mb-0 tw:font-mono tw:wrap-anywhere">
            {repository}
          </dd>
        </div>
        <div className="tw:min-w-0">
          <dt className="tw:font-medium tw:text-muted-foreground">
            Architecture
          </dt>
          <dd className="tw:mb-0 tw:font-mono tw:wrap-anywhere">{arch}</dd>
        </div>
      </dl>
      {children}
    </section>
  );
}
