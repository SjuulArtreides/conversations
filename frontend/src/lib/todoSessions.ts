import { useMemo, useSyncExternalStore } from "react";

export const TODO_SESSIONS_KEY = "conversations.tabs.todo-sessions";
const CHANGE_EVENT = "conversations-todo-sessions";

export function todoSessionKey(hostId: string, sessionId: string): string {
  return JSON.stringify([hostId, sessionId]);
}

function readTodoSessions(): string {
  try {
    return localStorage.getItem(TODO_SESSIONS_KEY) ?? "[]";
  } catch {
    return "[]";
  }
}

function parseTodoSessions(raw: string): Set<string> {
  try {
    const stored: unknown = JSON.parse(raw);
    if (Array.isArray(stored)) {
      return new Set(stored.filter((id): id is string => typeof id === "string"));
    }
  } catch {
    // Ignore unreadable preferences.
  }
  return new Set();
}

function subscribe(onChange: () => void): () => void {
  function onStorage(event: StorageEvent) {
    if (event.key === TODO_SESSIONS_KEY || event.key === null) onChange();
  }
  window.addEventListener(CHANGE_EVENT, onChange);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(CHANGE_EVENT, onChange);
    window.removeEventListener("storage", onStorage);
  };
}

export function useTodoSessions(): ReadonlySet<string> {
  const raw = useSyncExternalStore(subscribe, readTodoSessions, () => "[]");
  return useMemo(() => parseTodoSessions(raw), [raw]);
}

export function setSessionTodo(
  hostId: string,
  sessionId: string,
  inTodo: boolean,
): void {
  const sessions = parseTodoSessions(readTodoSessions());
  const key = todoSessionKey(hostId, sessionId);
  if (sessions.has(key) === inTodo) return;
  if (inTodo) sessions.add(key);
  else sessions.delete(key);
  localStorage.setItem(TODO_SESSIONS_KEY, JSON.stringify([...sessions]));
  window.dispatchEvent(new Event(CHANGE_EVENT));
}
