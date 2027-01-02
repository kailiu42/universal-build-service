import { act, renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, test, vi } from "vitest";
import {
  ProjectShortcutsProvider,
  useProjectShortcuts,
} from "./projectShortcuts";

const favoritesKey = "ubs:project-shortcuts:user:ada:favorites";
const recentKey = "ubs:project-shortcuts:user:ada:recent";

function forAda({ children }: { children: ReactNode }) {
  return (
    <ProjectShortcutsProvider identity="user:ada">
      {children}
    </ProjectShortcutsProvider>
  );
}

afterEach(() => {
  vi.restoreAllMocks();
  window.localStorage.removeItem(favoritesKey);
  window.localStorage.removeItem(recentKey);
});

test("validates stored lists independently and restores the last eight distinct projects in order", () => {
  window.localStorage.setItem(favoritesKey, "{invalid");
  window.localStorage.setItem(
    recentKey,
    JSON.stringify([
      "A",
      4,
      "Bad/name",
      "B",
      "home:ada",
      "C",
      "D",
      "E",
      "F",
      "G",
      "H",
      "A",
    ]),
  );
  const { result, unmount } = renderHook(useProjectShortcuts, {
    wrapper: forAda,
  });
  expect(result.current.favorites).toEqual([]);
  const recent = ["B", "home:ada", "C", "D", "E", "F", "G", "H"];
  expect(result.current.recent).toEqual(recent);
  act(() => {
    result.current.toggleFavorite("C");
    result.current.toggleFavorite("New");
    result.current.toggleFavorite("C");
  });
  unmount();

  const restored = renderHook(useProjectShortcuts, { wrapper: forAda });
  expect(restored.result.current.favorites).toEqual(["New"]);
  expect(restored.result.current.recent).toEqual(recent);
});

test("appends first visits and evicts only the earliest addition even after it is revisited", () => {
  const projects = ["A", "B", "C", "D", "E", "F", "G", "H"];
  const { result, unmount } = renderHook(useProjectShortcuts, {
    wrapper: forAda,
  });
  for (const [index, project] of projects.entries()) {
    act(() => result.current.recordVisit(project));
    expect(result.current.recent).toEqual(projects.slice(0, index + 1));
  }

  const writes = vi.spyOn(Storage.prototype, "setItem");
  act(() => {
    result.current.recordVisit("C");
    result.current.recordVisit("A");
  });
  expect(result.current.recent).toEqual(projects);
  expect(writes).not.toHaveBeenCalled();

  act(() => result.current.recordVisit("I"));
  const retained = ["B", "C", "D", "E", "F", "G", "H", "I"];
  expect(result.current.recent).toEqual(retained);
  unmount();
  const restored = renderHook(useProjectShortcuts, { wrapper: forAda });
  expect(restored.result.current.recent).toEqual(retained);
});

test("keeps in-memory changes isolated by identity while storage writes fail", () => {
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("Storage blocked", "QuotaExceededError");
  });
  let identity: string | undefined;
  function Wrapper({ children }: { children: ReactNode }) {
    return (
      <ProjectShortcutsProvider identity={identity}>
        {children}
      </ProjectShortcutsProvider>
    );
  }
  const { result, rerender } = renderHook(useProjectShortcuts, {
    wrapper: Wrapper,
  });
  act(() => result.current.recordVisit("Unresolved"));
  identity = "user:ada";
  rerender();
  act(() => {
    result.current.toggleFavorite("Private");
    result.current.recordVisit("Private");
    result.current.recordVisit("Second");
  });
  identity = "anonymous";
  rerender();
  expect(result.current.favorites).toEqual([]);
  expect(result.current.recent).toEqual([]);
  act(() => result.current.recordVisit("Public"));
  identity = "user:ada";
  rerender();
  expect(result.current.favorites).toEqual(["Private"]);
  expect(result.current.recent).toEqual(["Private", "Second"]);
  identity = undefined;
  rerender();
  expect(result.current.favorites).toEqual([]);
  expect(result.current.recent).toEqual([]);
});

test("applies current storage events without echoing and uses writes that have not emitted an event yet", () => {
  const storage = window.localStorage;
  const { result } = renderHook(useProjectShortcuts, { wrapper: forAda });
  storage.setItem(favoritesKey, '["Remote","Remote","/invalid"]');
  const writes = vi.spyOn(Storage.prototype, "setItem");
  act(() => {
    window.dispatchEvent(
      new StorageEvent("storage", {
        key: "ubs:project-shortcuts:user:other:favorites",
        newValue: '["Other"]',
        storageArea: storage,
      }),
    );
  });
  expect(result.current.favorites).toEqual([]);
  act(() => {
    window.dispatchEvent(
      new StorageEvent("storage", {
        key: favoritesKey,
        newValue: storage.getItem(favoritesKey),
        storageArea: storage,
      }),
    );
  });
  expect(result.current.favorites).toEqual(["Remote"]);
  expect(writes).not.toHaveBeenCalled();

  storage.setItem(favoritesKey, '["Remote","Newer"]');
  act(() => result.current.toggleFavorite("Remote"));
  expect(result.current.favorites).toEqual(["Newer"]);
  expect(storage.getItem(favoritesKey)).toBe('["Newer"]');

  storage.removeItem(favoritesKey);
  act(() => {
    window.dispatchEvent(
      new StorageEvent("storage", { key: favoritesKey, storageArea: storage }),
    );
  });
  expect(result.current.favorites).toEqual([]);
});
