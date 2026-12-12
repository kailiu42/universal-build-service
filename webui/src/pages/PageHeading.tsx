import { useEffect } from "react";

export function PageHeading({ title }: { title: string }) {
  useEffect(() => {
    document.title = `${title} – UBS`;
  }, [title]);

  return <h1>{title}</h1>;
}
