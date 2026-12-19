import { AgentReadinessIndicator } from "./AgentReadinessIndicator";
import { PrivateSessionActionsMenu } from "./PrivateSessionActionsMenu";
import { hostControl } from "@/lib/hostControl";
import { useToast } from "./ui/toast";
import {
  useMutation,
  useQuery,
  useQueries,
  useQueryClient,
} from "@tanstack/react-query";
import { api } from "@/lib/api";
import { endPrivateSession, unconfirmedStopsKey } from "@/lib/privateSessionLifecycle";
import { privateScope, usePendingCloses } from "@/lib/pendingClose";
import { LIVE_SESSIONS_QUERY_KEY } from "@/lib/useLiveSessions";
import * as React from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { cn } from "@/lib/utils";
import { projectListQuery, privateProjects } from "@/lib/privateProjects";
import { projectColorSpec } from "@/lib/projectColors";
import {
  groupSessionTabs,
  readCollapsedTabGroups,
  TAB_GROUPS_COLLAPSED_KEY,
  TODO_GROUP,
  UNGROUPED_GROUP_KEY,
  writeCollapsedTabGroups,
  type TabGroup,
  type TabProjectGroup,
} from "@/lib/tabGroups";
import {
  setSessionTodo,
  todoSessionKey,
  useTodoSessions,
} from "@/lib/todoSessions";
import { ProjectDot } from "./ProjectColorPicker";
import {
  useDismissLiveSession,
  useEndLiveSession,
} from "@/components/HostActions";
import {
  SessionActionsMenu,
  SessionActionsMenuFrame,
  sessionMenuItemClass,
} from "@/components/SessionActionsMenu";
import { useStartProjectSession } from "./useStartProjectSession";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import { Chevron } from "@/components/ui/chevron";
import { LockIcon } from "@/components/ui/lock-icon";
import {
  AttentionIndicator,
  ContextIcon,
  sessionContext,
} from "./SessionContext";
import { useNotifications, notificationSender } from "@/lib/useNotifications";
import { privateSessionTitle } from "./PrivateSessionCard";
import {
  listSessions,
  withoutReadiness,
  type SessionEntry,
} from "@/lib/privateChannel";
import { isPinned, usePairedHosts } from "@/lib/hostPairing";
import { useIsGuestHost, useSharedHosts } from "@/lib/sharedHosts";
import { isLocalHost } from "@/lib/localHost";
import { filterClosing } from "@/lib/pendingClose";
import { useLiveSwitchHotkey } from "@/lib/useLiveSwitchHotkey";
import { useAuth } from "@/lib/useAuth";
import {
  ensureSharedProjectOnHost,
  makeProjectShared,
  ProjectHostLinkRequired,
} from "@/lib/sharedProjects";
import { Button } from "./ui/button";
import { ConfirmProjectHostLink } from "./ConfirmProjectHostLink";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import type { AgentReadiness, LiveSession, Project, Visibility } from "@/lib/types";
export { TAB_GROUPS_COLLAPSED_KEY };

/** Basename of a filesystem path (last non-empty segment), or "" if none. */
function basename(path: string | null | undefined): string {
  if (!path) return "";
  const parts = path.split("/").filter(Boolean);
  return parts.length ? parts[parts.length - 1] : "";
}

/** A short, human label for a live session tab. */
function tabLabel(s: LiveSession): string {
  const title = s.title?.trim();
  if (title) return title;
  const base = basename(s.project_path);
  if (base) return base;
  // Fall back to a truncated id so the tab is never blank.
  return s.id.length > 8 ? `${s.id.slice(0, 8)}…` : s.id;
}

interface LiveTabsProps {
  /** All of the viewer's currently-active live sessions (from `GET /api/live`). */
  sessions: LiveSession[];
  /** The `:id` of the live session currently displayed. */
  currentId: string;
}

/**
 * A tab bar of the viewer's active live sessions. Clicking (or arrow-navigating
 * to + Enter/Space on) a tab switches the displayed live session by navigating
 * to `/sessions/<id>`. The current `:id` is highlighted (when it's one of them).
 *
 * Renders whenever there's at least one live session OTHER than the one being
 * viewed — i.e. something to switch to. On a live session that's the only one
 * there's nothing to switch to (hidden); but from a STORED session (whose id is
 * never in the live set) even a single live session is worth surfacing on top
 * as a jump target.
 *
 * Switching preserves the `?fullscreen=1` flag so a fullscreen switch stays
 * fullscreen (the in-overlay switcher relies on this). The first nine tabs show
 * their `Ctrl-A <n>` index — the same shortcut `useLiveSwitchHotkey` listens for.
 *
 * Every tab carries a ✕. On a tab the viewer authored it ENDS the session
 * (`POST /api/live/{id}/complete`, with a confirm) — graduating it and reaping
 * the owning `claude` process. On a not-mine tab (a session shared with the
 * viewer) it SOFT-CLOSES the session (`POST /api/live/{id}/dismiss`) — the
 * session drops out of the live list and graduates to a stored one, but the
 * owner's process keeps running. Reachable from the page tabs and the fullscreen
 * overlay switcher alike.
 */
export function LiveTabs({ sessions, currentId }: LiveTabsProps) {
  const { notifications, canRequest } = useNotifications();
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const { end, endingId } = useEndLiveSession(sessions, currentId);
  const { dismiss, dismissingId } = useDismissLiveSession(sessions, currentId);
  const [contextTarget, setContextTarget] = React.useState<{
    session: LiveSession;
    x: number;
    y: number;
  } | null>(null);
  const tabs = (): SessionTabItem[] =>
    sessions.map((session) => {
      const context = sessionContext(notifications, session.id);
      const isAuthor = session.viewer_is_author;
      const label = tabLabel(session);
      return {
        id: session.id,
        label,
        agent: session.agent,
        cli_attached: session.cli_attached,
        cwd: session.project_path,
        context,
        title: tabTitle(
          label,
          session.project_path,
          isAuthor,
          context.attention.map(
            (item) => `${notificationSender(item)}: ${item.message}`,
          ),
        ),
        onContext:
          isAuthor || canRequest
            ? (position) => setContextTarget({ session, ...position })
            : undefined,
        close: {
          label: `${isAuthor ? "End" : "Close"} ${tabLabel(session)}`,
          title: isAuthor ? "End session" : "Close (saved to sessions)",
          pending: isAuthor
            ? endingId === session.id
            : dismissingId === session.id,
          run: () => {
            if (isAuthor) void end(session.id);
            else void dismiss(session.id);
          },
        },
      };
    });
  return (
    <>
      <SessionTabs
        items={tabs}
        currentId={currentId}
        onSelect={(id) =>
          navigate(
            `/sessions/${encodeURIComponent(id)}${searchParams.get("fullscreen") === "1" ? "?fullscreen=1" : ""}`,
          )
        }
        onReorder={async (id, beforeId) => {
          await api.reorderLiveSession(id, beforeId);
          await queryClient.invalidateQueries({
            queryKey: LIVE_SESSIONS_QUERY_KEY,
          });
        }}
      />
      {contextTarget && (
        <SessionActionsMenu
          key={contextTarget.session.id}
          session={{
            ...contextTarget.session,
            title: tabLabel(contextTarget.session),
          }}
          sessions={sessions}
          currentId={currentId}
          context={contextTarget}
          onContextClose={() => setContextTarget(null)}
        />
      )}
    </>
  );
}

interface SessionTabItem {
  id: string;
  label: string;
  agent?: string;
  cli_attached?: boolean;
  readiness?: AgentReadiness;
  /** Working directory the agent is running against; rendered as the tab tooltip. */
  cwd?: string | null;
  /** True for private tabs (host-only channel); surfaces a lock icon on the tab. */
  isPrivate?: boolean;
  hostLabel?: string;
  tabHost?: string;
  group?: TabGroup | null;
  /** Only the host owner can change project membership. */
  projectLocked?: boolean;
  title?: string;
  context?: ReturnType<typeof sessionContext>;
  onContext?: (position: { x: number; y: number }) => void;
  close?: { label: string; title: string; pending: boolean; run: () => void };
}

/** Compose a tab tooltip: attention message wins; otherwise identity + project + cwd + hint. */
function tabTitle(
  label: string,
  cwd: string | null | undefined,
  isAuthor: boolean,
  attentionMessages: string[],
  projectName?: string | null,
): string {
  const attention = attentionMessages.join("\n\n");
  if (attention) return attention;
  const lines: string[] = [label];
  if (projectName) lines.push(`Project: ${projectName}`);
  if (cwd) lines.push(cwd);
  if (isAuthor) lines.push("Right-click to rename, set project, or share");
  return lines.join("\n");
}

export const VERTICAL_TABS_COLLAPSED_KEY =
  "conversations.verticalTabsCollapsed";
export const VERTICAL_TABS_WIDTH_KEY = "conversations.verticalTabsWidth";
export const VERTICAL_TABS_DEFAULT_WIDTH = 240;
export const VERTICAL_TABS_MIN_WIDTH = 160;
export const VERTICAL_TABS_MAX_WIDTH = 420;
const VERTICAL_TABS_KEYBOARD_STEP = 16;

function verticalTabsMaxWidth(): number {
  if (typeof window === "undefined" || window.innerWidth <= 0) {
    return VERTICAL_TABS_MAX_WIDTH;
  }
  return Math.max(
    VERTICAL_TABS_MIN_WIDTH,
    Math.min(VERTICAL_TABS_MAX_WIDTH, Math.floor(window.innerWidth * 0.4)),
  );
}

function clampVerticalTabsWidth(width: number): number {
  const max = verticalTabsMaxWidth();
  return Math.min(max, Math.max(VERTICAL_TABS_MIN_WIDTH, Math.round(width)));
}

function readStoredVerticalTabsWidth(): number {
  try {
    const raw = localStorage.getItem(VERTICAL_TABS_WIDTH_KEY);
    if (raw !== null) {
      const parsed = Number(raw);
      if (Number.isFinite(parsed)) return clampVerticalTabsWidth(parsed);
    }
  } catch {
    // Fall back to default when storage is unavailable.
  }
  return clampVerticalTabsWidth(VERTICAL_TABS_DEFAULT_WIDTH);
}

function readStoredVerticalTabsCollapsed(): boolean {
  try {
    return localStorage.getItem(VERTICAL_TABS_COLLAPSED_KEY) === "true";
  } catch {
    return false;
  }
}

/** Shared presentation and interactions; adapters supply routes and real actions. */
function SessionTabs({
  items,
  currentId,
  onSelect,
  onReorder,
  onAssignGroup,
  canAssignAcrossHosts,
  showTodo = false,
  onProjectMenu,
  singleRow = false,
  orientation = "horizontal",
  side = "left",
}: {
  singleRow?: boolean;
  orientation?: "horizontal" | "vertical";
  side?: "left" | "right";
  items: () => SessionTabItem[];
  currentId: string;
  onSelect: (id: string) => void;
  onReorder: (id: string, beforeId: string | null) => Promise<void>;
  onProjectMenu?: (
    group: TabProjectGroup,
    event: React.MouseEvent | React.KeyboardEvent,
  ) => void;
  showTodo?: boolean;
  canAssignAcrossHosts?: (
    sourceHostId: string,
    group: TabProjectGroup,
  ) => boolean;
  onAssignGroup?: (
    tabId: string,
    targetGroup: TabGroup | null,
  ) => Promise<void>;
}) {
  function projectMenuHandlers(group: TabGroup | null) {
    if (!group || !("projectId" in group) || !onProjectMenu) return;
    return {
      onContextMenu: (event: React.MouseEvent) => onProjectMenu(group, event),
      onKeyDown: (event: React.KeyboardEvent) => {
        if (
          event.key === "ContextMenu" ||
          (event.shiftKey && event.key === "F10")
        ) {
          onProjectMenu(group, event);
        }
      },
    };
  }

  const isVertical = orientation === "vertical";
  const savedSessions = items();
  const draggedId = React.useRef<string | null>(null);
  const lastDragPoint = React.useRef<string | null>(null);
  const [draggingId, setDraggingId] = React.useState<string | null>(null);
  const [dropGroupKey, setDropGroupKey] = React.useState<string | null>(null);
  const [preview, setPreview] = React.useState<string[] | null>(null);
  const sessions = preview
    ? [...savedSessions].sort((a, b) => {
        const left = preview.indexOf(a.id);
        const right = preview.indexOf(b.id);
        return (
          (left < 0 ? preview.length : left) -
          (right < 0 ? preview.length : right)
        );
      })
    : savedSessions;
  const reorder = useMutation({
    mutationFn: ({ id, beforeId }: { id: string; beforeId: string | null }) =>
      onReorder(id, beforeId),
    onSuccess: () => setPreview(null),
    onError: () => setPreview(null),
  });
  const assignGroup = useMutation({
    mutationFn: ({
      tabId,
      targetGroup,
    }: {
      tabId: string;
      targetGroup: TabGroup | null;
    }) =>
      onAssignGroup
        ? onAssignGroup(tabId, targetGroup)
        : Promise.resolve(),
  });
  const [collapsedGroups, setCollapsedGroups] = React.useState<Set<string>>(
    readCollapsedTabGroups,
  );
  const toggleGroupCollapsed = React.useCallback((groupKey: string) => {
    setCollapsedGroups((current) => {
      const next = new Set(current);
      if (next.has(groupKey)) next.delete(groupKey);
      else next.add(groupKey);
      writeCollapsedTabGroups(next);
      return next;
    });
  }, []);
  const { grouped, buckets } = groupSessionTabs(
    sessions,
    (s) => s.group ?? null,
    showTodo,
  );
  const sessionIndexById = new Map(sessions.map((s, idx) => [s.id, idx]));

  function groupKeyOf(session: SessionTabItem): string {
    return session.group?.key ?? UNGROUPED_GROUP_KEY;
  }

  function canAssignToGroup(
    sourceId: string | null,
    targetGroup: TabGroup | null,
  ): boolean {
    if (!sourceId || !onAssignGroup || assignGroup.isPending) return false;
    if (isVertical && collapsed) return false;
    const source = sessions.find((s) => s.id === sourceId);
    if (!source) return false;
    if (targetGroup === TODO_GROUP) return source.group !== TODO_GROUP;
    if (source.projectLocked) return false;
    if (
      targetGroup &&
      "hostId" in targetGroup &&
      source.tabHost &&
      targetGroup.hostId !== source.tabHost &&
      !canAssignAcrossHosts?.(source.tabHost, targetGroup)
    ) {
      return false;
    }
    const targetKey = targetGroup?.key ?? UNGROUPED_GROUP_KEY;
    return groupKeyOf(source) !== targetKey;
  }

  function clearDrag() {
    draggedId.current = null;
    lastDragPoint.current = null;
    setDraggingId(null);
    setDropGroupKey(null);
  }

  function move(index: number, direction: -1 | 1) {
    if (reorder.isPending) return;
    const target =
      direction === -1
        ? sessions[index - 1]?.id
        : (sessions[index + 2]?.id ?? null);
    reorder.mutate({ id: sessions[index].id, beforeId: target });
  }
  const [mobileOpen, setMobileOpen] = React.useState(false);
  const [collapsed, setCollapsed] = React.useState<boolean>(
    readStoredVerticalTabsCollapsed,
  );
  const [maxWidth, setMaxWidth] = React.useState<number>(verticalTabsMaxWidth);
  const [width, setWidth] = React.useState<number>(readStoredVerticalTabsWidth);
  const [resizing, setResizing] = React.useState(false);
  const widthRef = React.useRef(width);
  widthRef.current = width;
  const dragCleanupRef = React.useRef<(() => void) | null>(null);
  const tablistId = React.useId();
  const tablistRef = React.useRef<HTMLDivElement | null>(null);
  const tabRefs = React.useRef<(HTMLButtonElement | null)[]>([]);

  const persistWidth = React.useCallback((next: number) => {
    const clamped = clampVerticalTabsWidth(next);
    widthRef.current = clamped;
    setWidth(clamped);
    try {
      localStorage.setItem(VERTICAL_TABS_WIDTH_KEY, String(clamped));
    } catch {
      // Ignore storage quota or private-browsing restrictions.
    }
  }, []);

  const toggleCollapsed = React.useCallback(() => {
    setCollapsed((current) => {
      const next = !current;
      try {
        localStorage.setItem(VERTICAL_TABS_COLLAPSED_KEY, String(next));
      } catch {
        // Ignore storage quota or private-browsing restrictions.
      }
      return next;
    });
  }, []);

  React.useEffect(() => {
    if (!isVertical) return;
    const onWindowResize = () => {
      setMaxWidth(verticalTabsMaxWidth());
      const clamped = clampVerticalTabsWidth(widthRef.current);
      if (clamped !== widthRef.current) {
        widthRef.current = clamped;
        setWidth(clamped);
      }
    };
    window.addEventListener("resize", onWindowResize);
    return () => window.removeEventListener("resize", onWindowResize);
  }, [isVertical]);

  React.useEffect(() => () => dragCleanupRef.current?.(), []);

  const activeIndex = sessions.findIndex((s) => s.id === currentId);
  const currentIndex = Math.max(0, activeIndex);

  React.useLayoutEffect(() => {
    if ((!singleRow && !isVertical) || activeIndex < 0) return;
    const tab = tabRefs.current[currentIndex]?.parentElement;
    const strip = tablistRef.current;
    if (!strip || !tab) return;
    if (isVertical) {
      if (strip.scrollHeight <= strip.clientHeight) return;
      const visible = strip.getBoundingClientRect();
      const bounds = tab.getBoundingClientRect();
      if (bounds.top < visible.top) strip.scrollTop += bounds.top - visible.top;
      else if (bounds.bottom > visible.bottom)
        strip.scrollTop += bounds.bottom - visible.bottom;
      return;
    }
    if (strip.scrollWidth <= strip.clientWidth) return;
    const visible = strip.getBoundingClientRect();
    const bounds = tab.getBoundingClientRect();
    if (bounds.left < visible.left) strip.scrollLeft += bounds.left - visible.left;
    else if (bounds.right > visible.right) strip.scrollLeft += bounds.right - visible.right;
  }, [currentId, activeIndex, currentIndex, singleRow, isVertical, collapsed, grouped, collapsedGroups]);

  // A single tab still identifies the current session.
  if (sessions.length === 0) return null;

  const visibleTabIndices: number[] = [];
  if (grouped && !(isVertical && collapsed)) {
    for (const bucket of buckets) {
      const key = bucket.group?.key ?? UNGROUPED_GROUP_KEY;
      if ((bucket.group !== null || isVertical) && collapsedGroups.has(key)) {
        continue;
      }
      for (const item of bucket.items) {
        const idx = sessionIndexById.get(item.id);
        if (idx !== undefined) visibleTabIndices.push(idx);
      }
    }
  } else {
    for (let idx = 0; idx < sessions.length; idx++) visibleTabIndices.push(idx);
  }
  const focusableTabIndex = visibleTabIndices.includes(activeIndex)
    ? activeIndex
    : (visibleTabIndices[0] ?? -1);

  function focusTab(currentIdx: number, delta: number) {
    if (visibleTabIndices.length === 0) return;
    const pos = visibleTabIndices.indexOf(currentIdx);
    const nextPos =
      pos < 0
        ? 0
        : (pos + delta + visibleTabIndices.length) % visibleTabIndices.length;
    tabRefs.current[visibleTabIndices[nextPos]]?.focus();
  }

  function focusBoundary(end: boolean) {
    if (visibleTabIndices.length === 0) return;
    const target = end
      ? visibleTabIndices[visibleTabIndices.length - 1]
      : visibleTabIndices[0];
    tabRefs.current[target]?.focus();
  }

  function onTabContextMenu(event: React.MouseEvent, session: SessionTabItem) {
    if (!session.onContext) return;
    event.preventDefault();
    session.onContext({ x: event.clientX, y: event.clientY });
  }

  function onKeyDown(e: React.KeyboardEvent, index: number) {
    const openContext = sessions[index].onContext;
    if (openContext && (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10"))) {
      e.preventDefault();
      const bounds = e.currentTarget.getBoundingClientRect();
      openContext({ x: bounds.left, y: bounds.bottom });
      return;
    }
    if (
      e.altKey &&
      (isVertical
        ? e.key === "ArrowUp" || e.key === "ArrowDown"
        : e.key === "ArrowLeft" || e.key === "ArrowRight")
    ) {
      e.preventDefault();
      const direction =
        e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 1;
      const neighbor = sessions[index + direction];
      if (
        neighbor &&
        groupKeyOf(neighbor) === groupKeyOf(sessions[index])
      ) {
        move(index, direction);
      }
      return;
    }
    switch (e.key) {
      case "ArrowRight":
      case "ArrowDown":
        e.preventDefault();
        focusTab(index, 1);
        break;
      case "ArrowLeft":
      case "ArrowUp":
        e.preventDefault();
        focusTab(index, -1);
        break;
      case "Home":
        e.preventDefault();
        focusBoundary(false);
        break;
      case "End":
        e.preventDefault();
        focusBoundary(true);
        break;
    }
  }

  function isAfterMidpoint(
    event: React.DragEvent<HTMLDivElement>,
    bounds: DOMRect,
  ): boolean {
    return isVertical
      ? event.clientY >= bounds.top + bounds.height / 2
      : event.clientX >= bounds.left + bounds.width / 2;
  }

  function handleTabDragOver(
    event: React.DragEvent<HTMLDivElement>,
    target: SessionTabItem,
  ) {
    const id = draggedId.current;
    if (!id || reorder.isPending || assignGroup.isPending) return;
    const source = sessions.find((session) => session.id === id);
    if (!source) return;
    const targetGroup = target.group ?? null;
    if (groupKeyOf(source) !== groupKeyOf(target)) {
      event.stopPropagation();
      if (preview !== null) setPreview(null);
      if (canAssignToGroup(id, targetGroup)) {
        event.preventDefault();
        setDropGroupKey(groupKeyOf(target));
      } else if (dropGroupKey !== null) {
        setDropGroupKey(null);
      }
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (dropGroupKey !== null) setDropGroupKey(null);
    const point = `${event.clientX},${event.clientY}`;
    // Moving the tabs under a stationary pointer must not flip the preview.
    if (lastDragPoint.current === point) return;
    lastDragPoint.current = point;
    if (id === target.id) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const after = isAfterMidpoint(event, bounds);
    const ids = sessions
      .map((session) => session.id)
      .filter((value) => value !== id);
    ids.splice(ids.indexOf(target.id) + (after ? 1 : 0), 0, id);
    setPreview(ids);
  }

  function handleTabDrop(
    event: React.DragEvent<HTMLDivElement>,
    target: SessionTabItem,
    targetIndex: number,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const id = draggedId.current;
    clearDrag();
    if (!id || reorder.isPending || assignGroup.isPending) return;
    const source = sessions.find((session) => session.id === id);
    if (!source) return;
    const targetGroup = target.group ?? null;
    if (groupKeyOf(source) !== groupKeyOf(target)) {
      setPreview(null);
      if (canAssignToGroup(id, targetGroup)) {
        assignGroup.mutate({ tabId: id, targetGroup });
      }
      return;
    }
    if (preview) {
      const index = sessions.findIndex((session) => session.id === id);
      reorder.mutate({
        id,
        beforeId: sessions[index + 1]?.id ?? null,
      });
      return;
    }
    if (id === target.id) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const after = isAfterMidpoint(event, bounds);
    const beforeId = after ? (sessions[targetIndex + 1]?.id ?? null) : target.id;
    if (beforeId !== id) reorder.mutate({ id, beforeId });
  }

  function handleGroupDragOver(
    event: React.DragEvent,
    targetGroup: TabGroup | null,
  ) {
    const id = draggedId.current;
    if (!id) return;
    event.stopPropagation();
    if (preview !== null) setPreview(null);
    if (!canAssignToGroup(id, targetGroup)) {
      if (dropGroupKey !== null) setDropGroupKey(null);
      return;
    }
    event.preventDefault();
    setDropGroupKey(targetGroup?.key ?? UNGROUPED_GROUP_KEY);
  }

  function handleGroupDrop(
    event: React.DragEvent,
    targetGroup: TabGroup | null,
  ) {
    event.stopPropagation();
    const id = draggedId.current;
    const allowed = canAssignToGroup(id, targetGroup);
    clearDrag();
    setPreview(null);
    if (!allowed || !id) return;
    event.preventDefault();
    assignGroup.mutate({ tabId: id, targetGroup });
  }

  function onResizePointerDown(event: React.PointerEvent<HTMLDivElement>) {
    if (event.button !== 0) return;
    event.preventDefault();
    dragCleanupRef.current?.();
    const activePointerId = event.pointerId;
    const startX = event.clientX;
    const startWidth = widthRef.current;
    setResizing(true);
    event.currentTarget.setPointerCapture?.(activePointerId);

    const onMove = (moveEvent: PointerEvent) => {
      if (moveEvent.pointerId !== activePointerId) return;
      const delta =
        side === "left"
          ? moveEvent.clientX - startX
          : startX - moveEvent.clientX;
      const next = clampVerticalTabsWidth(startWidth + delta);
      widthRef.current = next;
      setWidth(next);
    };

    const finish = (endEvent: PointerEvent) => {
      if (endEvent.pointerId !== activePointerId) return;
      cleanup();
      persistWidth(widthRef.current);
    };

    const cleanup = () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", finish);
      setResizing(false);
      if (dragCleanupRef.current === cleanup) dragCleanupRef.current = null;
    };

    dragCleanupRef.current = cleanup;
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", finish);
  }

  function onResizeKeyDown(event: React.KeyboardEvent<HTMLDivElement>) {
    const widenDelta = side === "left" ? VERTICAL_TABS_KEYBOARD_STEP : -VERTICAL_TABS_KEYBOARD_STEP;
    switch (event.key) {
      case "ArrowRight":
        event.preventDefault();
        persistWidth(widthRef.current + widenDelta);
        break;
      case "ArrowLeft":
        event.preventDefault();
        persistWidth(widthRef.current - widenDelta);
        break;
      case "Home":
        event.preventDefault();
        persistWidth(VERTICAL_TABS_MIN_WIDTH);
        break;
      case "End":
        event.preventDefault();
        persistWidth(verticalTabsMaxWidth());
        break;
      case "Enter":
      case " ":
        event.preventDefault();
        persistWidth(VERTICAL_TABS_DEFAULT_WIDTH);
        break;
    }
  }

  const renderVerticalTab = (s: SessionTabItem) => {
    const i = sessionIndexById.get(s.id) ?? 0;
    const active = s.id === currentId;
    const { attention, share } = s.context ?? {
      attention: [],
      share: null,
    };
    const accentDot = s.group
      ? projectColorSpec(s.group.color).dot
      : null;
    return (
      <div
        key={s.id}
        className={cn(
          "relative flex items-center rounded-md transition-colors cursor-grab active:cursor-grabbing",
          collapsed ? "justify-center" : "w-full",
          attention.length > 0 &&
            "bg-red-500/20 text-red-700 dark:text-red-100 ring-1 ring-inset ring-red-500/60",
          active &&
            attention.length === 0 &&
            "bg-emerald-500/20 text-foreground shadow-xs ring-1 ring-inset ring-emerald-500/50",
          !active && attention.length === 0 && "hover:bg-muted/50",
        )}
        draggable={!reorder.isPending && !assignGroup.isPending}
        onDragStart={(event) => {
          draggedId.current = s.id;
          lastDragPoint.current = null;
          setDraggingId(s.id);
          setDropGroupKey(null);
          setPreview(null);
          event.dataTransfer.setData("text/plain", s.id);
          event.dataTransfer.effectAllowed = "move";
        }}
        onDragEnd={() => {
          if (draggedId.current) setPreview(null);
          clearDrag();
        }}
        onDragOver={(event) => handleTabDragOver(event, s)}
        onDrop={(event) => handleTabDrop(event, s, i)}
      >
        {collapsed ? (
          <button
            ref={(el) => {
              tabRefs.current[i] = el;
            }}
            role="tab"
            type="button"
            aria-selected={active}
            aria-label={
              attention.length > 0
                ? `${s.label} — needs attention`
                : s.label
            }
            aria-description="Drag to reorder, or press Alt+Up or Alt+Down"
            tabIndex={i === focusableTabIndex ? 0 : -1}
            title={s.title ?? s.label}
            onContextMenu={(event) => onTabContextMenu(event, s)}
            onClick={() => {
              if (!active) onSelect(s.id);
            }}
            onKeyDown={(e) => onKeyDown(e, i)}
            className={cn(
              "relative flex h-8 w-8 items-center justify-center rounded-md font-mono text-xs font-medium transition-colors focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring",
              active
                ? "text-foreground"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            {accentDot && (
              <span
                aria-hidden
                data-testid={`collapsed-tab-accent-${s.id}`}
                className={cn(
                  "pointer-events-none absolute bottom-1 left-0 top-1 w-[3px] rounded-full",
                  accentDot,
                )}
              />
            )}
            <span aria-hidden>{i < 9 ? i + 1 : "•"}</span>
            <span className="pointer-events-none absolute right-0.5 top-0.5">
              <AgentReadinessIndicator
                readiness={s.readiness}
                connected={s.cli_attached !== false}
              />
            </span>
          </button>
        ) : (
          <>
            <button
              ref={(el) => {
                tabRefs.current[i] = el;
              }}
              role="tab"
              type="button"
              aria-selected={active}
              aria-description="Drag to reorder, or press Alt+Up or Alt+Down"
              tabIndex={i === focusableTabIndex ? 0 : -1}
              title={s.title ?? s.label}
              onContextMenu={(event) => onTabContextMenu(event, s)}
              onClick={() => {
                if (!active) onSelect(s.id);
              }}
              onKeyDown={(e) => onKeyDown(e, i)}
              className={cn(
                "flex min-w-0 flex-1 items-center gap-1.5 rounded-md py-1.5 pl-2.5 pr-1 text-left text-sm font-medium transition-colors focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring",
                active
                  ? "text-foreground"
                  : "text-muted-foreground hover:text-foreground",
              )}
            >
              <AgentReadinessIndicator
                readiness={s.readiness}
                connected={s.cli_attached !== false}
              />
              {i < 9 && (
                <kbd
                  aria-hidden
                  title={`Ctrl-A ${i + 1}`}
                  className="shrink-0 rounded border border-border/60 bg-background/60 px-1 font-mono text-[10px] leading-tight text-muted-foreground"
                >
                  {i + 1}
                </kbd>
              )}
              {s.isPrivate && (
                <LockIcon
                  label="Private session"
                  title="Private session — stays on your host"
                  className="text-muted-foreground"
                />
              )}
              {s.agent === "codex" && (
                <span
                  aria-label="Codex session"
                  title="Codex session"
                  className="shrink-0 font-mono text-[11px] leading-none text-violet-500 dark:text-violet-300"
                >
                  ✦
                </span>
              )}
              {s.agent === "opencode" && (
                <span
                  aria-label="OpenCode session"
                  title="OpenCode session"
                  className="shrink-0 font-mono text-[11px] leading-none text-sky-600 dark:text-sky-300"
                >
                  ◇
                </span>
              )}
              <span className="min-w-0 flex-1 truncate">{s.label}</span>
              {s.hostLabel && (
                <span
                  title={s.hostLabel}
                  aria-label={`Host: ${s.hostLabel}`}
                  className="max-w-16 shrink-0 truncate rounded bg-muted px-1 text-[10px] text-muted-foreground"
                >
                  {s.hostLabel}
                </span>
              )}
            </button>
            {share && (
              <ContextIcon
                message={`${notificationSender(share)}: ${share.message}`}
              />
            )}
            <AttentionIndicator requests={attention} />
            {s.close && (
              <button
                type="button"
                aria-label={s.close.label}
                title={s.close.title}
                disabled={s.close.pending}
                onClick={(e) => {
                  e.stopPropagation();
                  s.close?.run();
                }}
                className="mr-1 flex h-4 w-4 shrink-0 items-center justify-center rounded text-muted-foreground/70 transition-colors hover:bg-foreground/10 hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
              >
                <span aria-hidden className="text-sm leading-none">
                  ×
                </span>
              </button>
            )}
          </>
        )}
      </div>
    );
  };

  if (isVertical) {
    const collapsePointsLeft =
      (side === "left" && !collapsed) || (side === "right" && collapsed);
    const hasUngroupedBucket = buckets.some((b) => b.group === null);
    const showDropToUngroup =
      !collapsed &&
      grouped &&
      !hasUngroupedBucket &&
      draggingId !== null &&
      canAssignToGroup(draggingId, null);
    return (
      <div
        data-testid="live-terminal-tabs-rail"
        data-side={side}
        className="relative flex min-h-0 shrink-0"
      >
        <aside
          aria-label="Session tabs"
          style={collapsed ? undefined : { width: `${width}px` }}
          className={cn(
            "flex min-h-0 flex-col rounded-lg border border-border bg-card/60",
            collapsed ? "w-11 items-center px-1.5 py-2" : "p-2",
          )}
        >
          <div
            className={cn(
              "flex shrink-0 items-center gap-1.5",
              collapsed ? "justify-center" : "mb-2 justify-between px-1",
            )}
          >
            {!collapsed && (
              <span className="min-w-0 truncate text-xs font-semibold text-muted-foreground">
                Sessions
                <span className="ml-1.5 font-normal text-muted-foreground/70">
                  {sessions.length}
                </span>
              </span>
            )}
            <button
              type="button"
              aria-controls={tablistId}
              aria-expanded={!collapsed}
              aria-label={
                collapsed ? "Expand session tabs" : "Collapse session tabs"
              }
              title={
                collapsed ? "Expand session tabs" : "Collapse session tabs"
              }
              onClick={(event) => {
                toggleCollapsed();
                // Mouse click shouldn't trap keyboard focus away from the terminal.
                if (event.detail > 0) event.currentTarget.blur();
              }}
              className="flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted/60 hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
            >
              <svg
                aria-hidden
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinecap="round"
                strokeLinejoin="round"
                className="h-3.5 w-3.5"
              >
                {collapsePointsLeft ? (
                  <path d="M10 3.5 5.5 8 10 12.5" />
                ) : (
                  <path d="M6 3.5 10.5 8 6 12.5" />
                )}
              </svg>
            </button>
          </div>
          <div
            id={tablistId}
            ref={tablistRef}
            role="tablist"
            aria-label="Live sessions"
            aria-orientation="vertical"
            onDragOver={(event) => {
              if (event.target === event.currentTarget && dropGroupKey !== null) {
                setDropGroupKey(null);
              }
              if (draggedId.current && preview) event.preventDefault();
            }}
            onDrop={(event) => {
              const id = draggedId.current;
              if (!id || !preview || reorder.isPending) return;
              event.preventDefault();
              clearDrag();
              const index = sessions.findIndex((session) => session.id === id);
              reorder.mutate({
                id,
                beforeId: sessions[index + 1]?.id ?? null,
              });
            }}
            className={cn(
              // Keep a long tab list from determining the windowed terminal's height.
              "flex min-h-0 flex-1 flex-col gap-1 overflow-y-auto overflow-x-hidden [contain:size]",
              collapsed && "mt-2 w-full items-center",
            )}
          >
            {!grouped || collapsed
              ? sessions.map(renderVerticalTab)
              : buckets.map((bucket) => {
                  const group = bucket.group;
                  const key = group?.key ?? UNGROUPED_GROUP_KEY;
                  const project = group && "projectId" in group ? group : null;
                  const groupId =
                    project?.projectId ?? (group ? "todo" : "ungrouped");
                  const isGroupCollapsed = collapsedGroups.has(key);
                  const containsActive = bucket.items.some(
                    (item) => item.id === currentId,
                  );
                  const isDropTarget = dropGroupKey === key;
                  const spec = group ? projectColorSpec(group.color) : null;
                  return (
                    <div
                      key={key}
                      data-testid={`tab-group-${groupId}`}
                      className="flex flex-col gap-1"
                    >
                      <div
                        onDragOver={(event) =>
                          handleGroupDragOver(event, group)
                        }
                        onDrop={(event) => handleGroupDrop(event, group)}
                        {...projectMenuHandlers(group)}
                        className={cn(
                          "flex items-center gap-1 rounded-md px-1 py-1 text-xs transition-colors",
                          isDropTarget &&
                            "bg-accent/70 ring-1 ring-inset ring-ring",
                        )}
                      >
                        <button
                          type="button"
                          aria-expanded={!isGroupCollapsed}
                          aria-label={`${isGroupCollapsed ? "Expand" : "Collapse"} ${group ? group.name : "Ungrouped"} group`}
                          onClick={() => toggleGroupCollapsed(key)}
                          className="flex min-w-0 flex-1 items-center gap-1.5 text-left font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          <Chevron
                            open={!isGroupCollapsed}
                            className="h-3 w-3 shrink-0"
                          />
                          {group && (
                            <ProjectDot color={group.color} className="size-2" />
                          )}
                          <span className="min-w-0 flex-1 truncate">
                            {group ? group.name : "Ungrouped"}
                          </span>
                          {project?.hostLabel && (
                            <span
                              title={project.hostLabel}
                              className="max-w-14 shrink-0 truncate rounded bg-muted px-1 text-[10px] font-normal text-muted-foreground"
                            >
                              {project.hostLabel}
                            </span>
                          )}
                          {isGroupCollapsed && containsActive && (
                            <span
                              aria-label="Contains active session"
                              className="size-1.5 shrink-0 rounded-full bg-emerald-400"
                            />
                          )}
                          <span className="shrink-0 font-normal text-muted-foreground/70">
                            {bucket.items.length}
                          </span>
                        </button>
                        {project && (
                          <Link
                            to={project.href}
                            aria-label={`Open project ${project.name}`}
                            title={`Open project ${project.name} (view and reopen stopped sessions)`}
                            className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
                          >
                            <svg
                              aria-hidden
                              viewBox="0 0 16 16"
                              fill="none"
                              stroke="currentColor"
                              strokeWidth="1.6"
                              strokeLinecap="round"
                              strokeLinejoin="round"
                              className="h-3 w-3"
                            >
                              <path d="M5 11 11 5" />
                              <path d="M6 5h5v5" />
                            </svg>
                          </Link>
                        )}
                      </div>
                      {!isGroupCollapsed && (
                        <div
                          className={cn(
                            "flex flex-col gap-1",
                            spec && `ml-1.5 border-l-2 pl-1.5 ${spec.accentBorder}`,
                          )}
                        >
                          {bucket.items.map(renderVerticalTab)}
                        </div>
                      )}
                    </div>
                  );
                })}
            {showDropToUngroup && (
              <div
                data-testid="tab-group-drop-ungroup"
                onDragOver={(event) => handleGroupDragOver(event, null)}
                onDrop={(event) => handleGroupDrop(event, null)}
                className={cn(
                  "mt-1 rounded-md border border-dashed border-border px-2 py-1.5 text-center text-xs text-muted-foreground transition-colors",
                  dropGroupKey === UNGROUPED_GROUP_KEY &&
                    "border-ring bg-accent/60 text-foreground",
                )}
              >
                Drop here to ungroup
              </div>
            )}
          </div>
          {reorder.error && (
            <p role="alert" className="mt-2 text-xs text-destructive">
              {reorder.error.message}
            </p>
          )}
        </aside>
        {!collapsed && (
          <div
            role="separator"
            tabIndex={0}
            aria-orientation="vertical"
            aria-label="Resize session tabs"
            aria-valuemin={VERTICAL_TABS_MIN_WIDTH}
            aria-valuemax={maxWidth}
            aria-valuenow={width}
            title="Drag to resize, or double-click to reset width"
            onPointerDown={onResizePointerDown}
            onDoubleClick={() => persistWidth(VERTICAL_TABS_DEFAULT_WIDTH)}
            onKeyDown={onResizeKeyDown}
            className={cn(
              "group/resize absolute inset-y-2 z-10 flex w-3 cursor-col-resize select-none touch-none items-center justify-center focus-visible:outline-hidden",
              side === "left" ? "-right-3" : "-left-3",
            )}
          >
            <span
              aria-hidden
              className={cn(
                "h-full w-1 rounded-full transition-colors",
                resizing
                  ? "bg-primary/70"
                  : "bg-transparent group-hover/resize:bg-primary/50 group-focus-visible/resize:bg-primary/70",
              )}
            />
          </div>
        )}
      </div>
    );
  }

  const renderHorizontalTab = (s: SessionTabItem) => {
    const i = sessionIndexById.get(s.id) ?? 0;
    const active = s.id === currentId;
    const { attention, share } = s.context ?? {
      attention: [],
      share: null,
    };
    return (
      <div
        key={s.id}
        className={cn(
          "relative inline-flex max-w-[20rem] items-center rounded-md transition-colors cursor-grab active:cursor-grabbing",
          singleRow && "md:shrink-0",
          dropGroupKey === groupKeyOf(s) && "ring-1 ring-inset ring-ring",
          attention.length > 0 &&
            "bg-red-500/20 text-red-700 dark:text-red-100 ring-1 ring-inset ring-red-500/60",
          active &&
            attention.length === 0 &&
            "bg-emerald-500/20 text-foreground shadow-xs ring-1 ring-inset ring-emerald-500/50",
        )}
        draggable={!reorder.isPending && !assignGroup.isPending}
        onDragStart={(event) => {
          draggedId.current = s.id;
          lastDragPoint.current = null;
          setDraggingId(s.id);
          setDropGroupKey(null);
          setPreview(null);
          event.dataTransfer.setData("text/plain", s.id);
          event.dataTransfer.effectAllowed = "move";
        }}
        onDragEnd={() => {
          // A completed drop clears the drag id but keeps its pending preview.
          if (draggedId.current) setPreview(null);
          clearDrag();
        }}
        onDragOver={(event) => handleTabDragOver(event, s)}
        onDrop={(event) => handleTabDrop(event, s, i)}
      >
        <button
          ref={(el) => {
            tabRefs.current[i] = el;
          }}
          role="tab"
          type="button"
          aria-selected={active}
          aria-description="Drag to reorder, or press Alt+Left or Alt+Right"
          tabIndex={i === focusableTabIndex ? 0 : -1}
          title={s.title ?? s.label}
          onContextMenu={(event) => onTabContextMenu(event, s)}
          onClick={() => {
            if (!active) {
              setMobileOpen(false);
              onSelect(s.id);
            }
          }}
          onKeyDown={(e) => onKeyDown(e, i)}
          className={cn(
            "inline-flex min-w-0 items-center gap-1.5 rounded-md py-1.5 pl-3 pr-1.5 text-sm font-medium transition-colors focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring",
            active
              ? "text-foreground"
              : "text-muted-foreground hover:text-foreground",
          )}
        >
          <AgentReadinessIndicator
            readiness={s.readiness}
            connected={s.cli_attached !== false}
          />
          {i < 9 && (
            <kbd
              aria-hidden
              title={`Ctrl-A ${i + 1}`}
              className="shrink-0 rounded border border-border/60 bg-background/60 px-1 font-mono text-[10px] leading-tight text-muted-foreground"
            >
              {i + 1}
            </kbd>
          )}
          {s.isPrivate && (
            <LockIcon
              label="Private session"
              title="Private session — stays on your host"
              className="text-muted-foreground"
            />
          )}
          {s.agent === "codex" && (
            <span
              aria-label="Codex session"
              title="Codex session"
              className="shrink-0 font-mono text-[11px] leading-none text-violet-500 dark:text-violet-300"
            >
              ✦
            </span>
          )}
          {s.agent === "opencode" && (
            <span
              aria-label="OpenCode session"
              title="OpenCode session"
              className="shrink-0 font-mono text-[11px] leading-none text-sky-600 dark:text-sky-300"
            >
              ◇
            </span>
          )}
          <span className="truncate">{s.label}</span>
          {s.hostLabel && (
            <span
              title={s.hostLabel}
              aria-label={`Host: ${s.hostLabel}`}
              className="max-w-16 shrink-0 truncate rounded bg-muted px-1 text-[10px] text-muted-foreground"
            >
              {s.hostLabel}
            </span>
          )}
        </button>
        {share && (
          <ContextIcon
            message={`${notificationSender(share)}: ${share.message}`}
          />
        )}
        <AttentionIndicator requests={attention} />
        {s.close && (
          <button
            type="button"
            aria-label={s.close.label}
            title={s.close.title}
            disabled={s.close.pending}
            onClick={(e) => {
              e.stopPropagation();
              s.close?.run();
            }}
            className="mr-1 flex h-4 w-4 shrink-0 items-center justify-center rounded text-muted-foreground/70 transition-colors hover:bg-foreground/10 hover:text-foreground focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
          >
            <span aria-hidden className="text-sm leading-none">
              ×
            </span>
          </button>
        )}
      </div>
    );
  };

  return (
    <>
      <div className="min-w-0 max-w-full">
        <button
          type="button"
          aria-controls={tablistId}
          aria-expanded={mobileOpen}
          aria-label={`${mobileOpen ? "Hide" : "Show"} live sessions`}
          onClick={() => setMobileOpen((open) => !open)}
          className="flex w-full items-center justify-between gap-3 rounded-lg border border-border bg-muted/40 px-3 py-2 text-sm font-medium text-foreground transition-colors hover:bg-muted md:hidden"
        >
          <span className="min-w-0 truncate">
            Live sessions
            <span className="ml-2 text-xs font-normal text-muted-foreground">
              {sessions.length}
            </span>
          </span>
          <Chevron open={mobileOpen} />
        </button>
        <div
          id={tablistId}
          ref={tablistRef}
          role="tablist"
          aria-label="Live sessions"
          onDragOver={(event) => {
            if (draggedId.current) event.preventDefault();
          }}
          onDrop={(event) => {
            const id = draggedId.current;
            if (!id || !preview || reorder.isPending) return;
            event.preventDefault();
            clearDrag();
            const index = sessions.findIndex((session) => session.id === id);
            reorder.mutate({ id, beforeId: sessions[index + 1]?.id ?? null });
          }}
          className={cn(
            "max-w-full flex-wrap items-center gap-1 rounded-lg border border-border bg-muted/40 p-1 md:inline-flex",
            mobileOpen ? "mt-2 flex" : "hidden",
            "md:mt-0",
            singleRow && "md:flex md:flex-nowrap md:overflow-x-auto",
          )}
        >
          {!grouped
            ? sessions.map(renderHorizontalTab)
            : buckets.map((bucket, bucketIndex) => {
                const group = bucket.group;
                if (!group) {
                  return (
                    <React.Fragment key={UNGROUPED_GROUP_KEY}>
                      {bucketIndex > 0 && (
                        <span
                          aria-hidden
                          className="mx-0.5 hidden h-4 w-px shrink-0 bg-border md:inline-block"
                        />
                      )}
                      {bucket.items.map(renderHorizontalTab)}
                    </React.Fragment>
                  );
                }
                const key = group.key;
                const project = "projectId" in group ? group : null;
                const groupId = project?.projectId ?? "todo";
                const isGroupCollapsed = collapsedGroups.has(key);
                const containsActive = bucket.items.some(
                  (item) => item.id === currentId,
                );
                const isDropTarget = dropGroupKey === key;
                const spec = projectColorSpec(group.color);
                return (
                  <React.Fragment key={key}>
                    {bucketIndex > 0 && (
                      <span
                        aria-hidden
                        className="mx-0.5 hidden h-4 w-px shrink-0 bg-border md:inline-block"
                      />
                    )}
                    <div
                      data-testid={`tab-group-pill-${groupId}`}
                      onDragOver={(event) => handleGroupDragOver(event, group)}
                      onDrop={(event) => handleGroupDrop(event, group)}
                      {...projectMenuHandlers(group)}
                      className={cn(
                        "inline-flex shrink-0 items-center rounded-md border text-xs font-medium transition-colors",
                        spec.groupPill,
                        isDropTarget && "ring-2 ring-ring",
                      )}
                    >
                      <button
                        type="button"
                        aria-expanded={!isGroupCollapsed}
                        aria-label={`${isGroupCollapsed ? "Expand" : "Collapse"} ${group.name} group`}
                        title={`${group.name} (${bucket.items.length} active) — click to ${isGroupCollapsed ? "expand" : "collapse"}`}
                        onClick={() => toggleGroupCollapsed(key)}
                        className="inline-flex h-7 max-w-40 items-center gap-1.5 pl-1.5 pr-1.5 focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
                      >
                        <Chevron
                          open={!isGroupCollapsed}
                          className="h-3 w-3 shrink-0 opacity-75"
                        />
                        <ProjectDot color={group.color} className="size-1.5" />
                        <span className="truncate">{group.name}</span>
                        {project?.hostLabel && (
                          <span
                            title={project.hostLabel}
                            className="max-w-12 shrink-0 truncate rounded bg-background/40 px-1 text-[10px] font-normal opacity-80"
                          >
                            {project.hostLabel}
                          </span>
                        )}
                        {isGroupCollapsed && (
                          <span className="shrink-0 text-[10px] opacity-80">
                            {bucket.items.length}
                          </span>
                        )}
                        {isGroupCollapsed && containsActive && (
                          <span
                            aria-label="Contains active session"
                            className="size-1.5 shrink-0 rounded-full bg-emerald-400"
                          />
                        )}
                      </button>
                      {project && (
                        <Link
                          to={project.href}
                          aria-label={`Open project ${project.name}`}
                          title={`Open project ${project.name}`}
                          className="inline-flex h-7 w-5 shrink-0 items-center justify-center rounded-r-md opacity-70 transition-opacity hover:opacity-100 focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring"
                        >
                          <svg
                            aria-hidden
                            viewBox="0 0 16 16"
                            fill="none"
                            stroke="currentColor"
                            strokeWidth="1.6"
                            strokeLinecap="round"
                            strokeLinejoin="round"
                            className="h-3 w-3"
                          >
                            <path d="M5 11 11 5" />
                            <path d="M6 5h5v5" />
                          </svg>
                        </Link>
                      )}
                    </div>
                    {!isGroupCollapsed && (
                      <div
                        data-testid={`tab-group-items-${groupId}`}
                        className={cn(
                          "inline-flex items-center gap-1 border-t-2 pt-0.5",
                          !singleRow && "flex-wrap",
                          singleRow && "md:shrink-0",
                          spec.accentBorder,
                        )}
                      >
                        {bucket.items.map(renderHorizontalTab)}
                      </div>
                    )}
                  </React.Fragment>
                );
              })}
          {grouped &&
            !buckets.some((b) => b.group === null) &&
            draggingId !== null &&
            canAssignToGroup(draggingId, null) && (
              <div
                data-testid="tab-group-drop-ungroup"
                onDragOver={(event) => handleGroupDragOver(event, null)}
                onDrop={(event) => handleGroupDrop(event, null)}
                className={cn(
                  "inline-flex h-7 shrink-0 items-center rounded-md border border-dashed border-border px-2 text-xs text-muted-foreground transition-colors",
                  dropGroupKey === UNGROUPED_GROUP_KEY &&
                    "border-ring bg-accent/60 text-foreground",
                )}
              >
                Drop to ungroup
              </div>
            )}
        </div>
      </div>
      {reorder.error && (
        <p role="alert" className="text-sm text-destructive">
          {reorder.error.message}
        </p>
      )}
    </>
  );
}

/** Read running sessions on paired and shared hosts without prompting for access. */
export function AllHostSessionTabs(props: {
  singleRow?: boolean;
  orientation?: "horizontal" | "vertical";
  side?: "left" | "right";
  sessions: SessionEntry[];
  hostId: string;
  currentId: string;
}) {
  const { hosts } = usePairedHosts();
  const shared = useSharedHosts();
  const pairedIds = new Set(hosts.map((host) => host.id));
  const remoteHosts = [
    ...hosts,
    ...shared
      .filter((host) => !pairedIds.has(host.id))
      .map((host) => ({ id: host.id, label: host.ownerEmail || host.label })),
  ];
  const others = isLocalHost()
    ? []
    : remoteHosts.filter((host) => host.id !== props.hostId);
  const queries = useQueries({
    queries: others.map((host) => ({
      queryKey: ["private", host.id, "active-sessions"],
      queryFn: async () =>
        filterClosing(
          privateScope(host.id),
          await hostControl.privateRead(
            host.id,
            (channel) => listSessions(channel, { runningOnly: true }),
            { allowUnlock: false },
          ),
        ),
      retry: false,
      refetchInterval: 5_000,
    })),
  });
  return (
    <PrivateSessionTabs
      {...props}
      otherHosts={others.map((host, i) => ({
        hostId: host.id,
        label: host.label,
        sessions: queries[i].isError
          ? withoutReadiness(queries[i].data ?? [])
          : (queries[i].data ?? []),
      }))}
      hostLabel={remoteHosts.find((host) => host.id === props.hostId)?.label}
    />
  );
}

/** Host-list adapter: no fabricated remote session or central mutation authority. */
export function PrivateSessionTabs({
  sessions,
  hostId,
  currentId,
  otherHosts = [],
  hostLabel,
  singleRow,
  orientation = "horizontal",
  side = "left",
}: {
  singleRow?: boolean;
  orientation?: "horizontal" | "vertical";
  side?: "left" | "right";
  otherHosts?: { hostId: string; label: string; sessions: SessionEntry[] }[];
  hostLabel?: string;
  sessions: SessionEntry[];
  hostId: string;
  currentId: string;
}) {
  const multiHost = !!hostLabel || otherHosts.length > 0;
  const currentKey = multiHost ? `${hostId}:${currentId}` : currentId;
  const closing = usePendingCloses();
  const { start: startInProject, busy: startingProjectSession } =
    useStartProjectSession();
  const [projectMenu, setProjectMenu] = React.useState<{
    group: TabProjectGroup;
    trigger: HTMLButtonElement | null;
    x: number;
    y: number;
  } | null>(null);
  const [projectHostPicker, setProjectHostPicker] = React.useState<{
    group: TabProjectGroup;
    trigger: HTMLButtonElement | null;
  } | null>(null);
  const tabsByHost = [
    { hostId, label: hostLabel, sessions },
    ...otherHosts,
  ];
  const unconfirmedByHost = useQueries({
    queries: tabsByHost.map(({ hostId }) => ({
      queryKey: unconfirmedStopsKey(hostId),
      queryFn: () => [] as SessionEntry[],
      enabled: false,
      gcTime: Infinity,
    })),
  });
  const entries = tabsByHost.flatMap((host, index) => {
    const unconfirmed = new Map(
      (unconfirmedByHost[index].data ?? []).map((row) => [row.id, row]),
    );
    const rows = new Map(host.sessions.map((row) => [row.id, row]));
    for (const [id, saved] of unconfirmed) {
      const row = rows.get(id);
      if (!row?.running) rows.set(id, saved);
    }
    return [...rows.values()].map((session) => ({
      ...session,
      id: multiHost ? `${host.hostId}:${session.id}` : session.id,
      tabHost: host.hostId,
      hostLabel: host.label,
      nativeId: session.id,
      stopUnconfirmed: unconfirmed.has(session.id),
    }));
  });
  const resolve = (id: string) => entries.find((entry) => entry.id === id);
  const { notifications } = useNotifications();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const { toast } = useToast();
  const [contextTarget, setContextTarget] = React.useState<{
    session: SessionEntry;
    hostId: string;
    x: number;
    y: number;
  } | null>(null);
  async function end(id: string) {
    const entry = resolve(id);
    if (!entry) return;
    const hostId = entry.tabHost;
    const nativeId = entry.nativeId;
    // The viewer can hop off the current tab before the host answers.
    if (id === currentKey) {
      const next = running.find((entry) => entry.id !== id);
      if (next) select(next.id);
    }

    await endPrivateSession(
      queryClient,
      hostId,
      { ...entry, id: nativeId },
      (message) => toast(message, "error"),
    );
  }
  const [searchParams] = useSearchParams();
  const storageKey = multiHost
    ? "conversations.private-tabs:all-hosts"
    : `conversations.private-tabs:${hostId}`;
  const [order, setOrder] = React.useState<string[]>(() => {
    try {
      const stored: unknown = JSON.parse(
        localStorage.getItem(storageKey) ?? "[]",
      );
      return Array.isArray(stored)
        ? stored.filter((id): id is string => typeof id === "string")
        : [];
    } catch {
      return [];
    }
  });
  const baseRunning = entries
    .filter((s) => s.running && !closing(privateScope(s.tabHost), s.nativeId))
    .sort((a, b) => {
      const ai = order.indexOf(a.id),
        bi = order.indexOf(b.id);
      return (
        (ai < 0 ? order.length : ai) - (bi < 0 ? order.length : bi) ||
        (multiHost ? a.tabHost.localeCompare(b.tabHost) : 0)
      );
    });
  const hostsNeedingProjects = Array.from(
    new Set(
      baseRunning
        .filter((s) => Boolean(s.project_id))
        .map((s) => s.tabHost),
    ),
  ).sort();
  const isGuestHost = useIsGuestHost();
  const projectQueries = useQueries({
    queries: hostsNeedingProjects.map((projectHostId) => ({
      ...projectListQuery(projectHostId, isGuestHost(projectHostId)),
      staleTime: 60_000,
      retry: false,
    })),
  });
  const projectsByHost = new Map<string, Project>();
  hostsNeedingProjects.forEach((projectHostId, idx) => {
    for (const p of projectQueries[idx]?.data ?? []) {
      projectsByHost.set(`${projectHostId}:${p.id}`, p);
    }
  });
  const { user } = useAuth();
  const { hosts: pairedHosts } = usePairedHosts();
  const ownedHosts = pairedHosts.filter(isPinned);
  const sharedProjects = useQuery({
    queryKey: ["projects-explicit", user?.email],
    queryFn: () => api.projects(),
    enabled: !!user && hostsNeedingProjects.length > 0,
    staleTime: 60_000,
    refetchOnWindowFocus: true,
  });
  const activeProjectIds = new Set(
    baseRunning.map((session) => session.project_id),
  );
  const activeSharedProjects = user
    ? (sharedProjects.data ?? []).filter((p) => activeProjectIds.has(p.id))
    : [];
  const sharedDetails = useQueries({
    queries: activeSharedProjects.map((p) => ({
      queryKey: ["project", p.id, user?.email],
      queryFn: () => api.getProject(p.id),
      staleTime: 60_000,
      refetchOnWindowFocus: true,
    })),
  });
  const sharedById = new Map(
    sharedDetails.flatMap(({ data, isError }) =>
      data && !isError ? [[data.project.id, data] as const] : [],
    ),
  );
  const projectGroupOf = (
    session: (typeof baseRunning)[number],
  ): TabProjectGroup | null => {
    if (!session.project_id) return null;
    const shared = sharedById.get(session.project_id);
    if (shared?.hosts?.some((host) => host.host_id === session.tabHost)) {
      return {
        key: `project:${shared.project.id}`,
        hostId: session.tabHost,
        projectId: shared.project.id,
        name: shared.project.name,
        color: shared.project.color ?? null,
        href: `/projects/${encodeURIComponent(shared.project.id)}`,
        shared: true,
      };
    }
    const project = projectsByHost.get(
      `${session.tabHost}:${session.project_id}`,
    );
    if (!project) return null;
    return {
      key: `${session.tabHost}:${project.id}`,
      hostId: session.tabHost,
      projectId: project.id,
      name: project.name,
      color: project.color ?? null,
      href: isGuestHost(session.tabHost)
        ? `/shared/project/${encodeURIComponent(project.id)}?host=${encodeURIComponent(session.tabHost)}`
        : `/projects/private/${encodeURIComponent(session.tabHost)}/${encodeURIComponent(project.id)}`,
      hostLabel: multiHost ? session.hostLabel : undefined,
    };
  };
  function projectLaunchHosts(group: TabProjectGroup) {
    const linked = sharedById.get(group.projectId)?.hosts ?? [];
    return ownedHosts.filter((host) =>
      linked.some((row) => row.host_id === host.id),
    );
  }
  const [pendingMove, setPendingMove] = React.useState<{
    tabId: string;
    group: TabProjectGroup;
    link?: ProjectHostLinkRequired;
  } | null>(null);
  const todoSessions = useTodoSessions();
  function updateTodo(hostId: string, sessionId: string, inTodo: boolean) {
    try {
      setSessionTodo(hostId, sessionId, inTodo);
    } catch {
      toast("Could not save the TODO group in this browser.", "error");
    }
  }
  const contextInTodo = contextTarget
    ? todoSessions.has(
        todoSessionKey(contextTarget.hostId, contextTarget.session.id),
      )
    : false;
  const groupOf = (session: (typeof baseRunning)[number]) =>
    todoSessions.has(todoSessionKey(session.tabHost, session.nativeId))
      ? TODO_GROUP
      : projectGroupOf(session);
  const running = groupSessionTabs(baseRunning, groupOf).buckets.flatMap(
    (bucket) => bucket.items,
  );
  const select = (id: string) => {
    const entry = resolve(id);
    if (!entry) return;
    const params = new URLSearchParams();
    if (searchParams.get("fullscreen") === "1") params.set("fullscreen", "1");
    if (hostLabel || otherHosts.length || isGuestHost(entry.tabHost))
      params.set("host", entry.tabHost);
    navigate(
      `/private/${encodeURIComponent(entry.nativeId)}${params.size ? `?${params}` : ""}`,
    );
  };
  function canAssignAcrossHosts(sourceHostId: string, group: TabProjectGroup) {
    return (
      !!user &&
      ownedHosts.some((host) => host.id === sourceHostId) &&
      (group.shared === true ||
        ownedHosts.some((host) => host.id === group.hostId))
    );
  }

  const moveSession = useMutation({
    mutationFn: async ({
      tabId,
      group,
      approvedVisibility,
    }: {
      tabId: string;
      group: TabGroup | null;
      approvedVisibility?: Visibility;
    }) => {
      const entry = resolve(tabId);
      if (!entry) return;
      if (group === TODO_GROUP) {
        updateTodo(entry.tabHost, entry.nativeId, true);
        return;
      }
      if (isGuestHost(entry.tabHost)) return;
      const project = group && "projectId" in group ? group : null;
      const crossHost = project && project.hostId !== entry.tabHost;
      const nextProjectId = project?.projectId ?? null;
      if (crossHost) {
        const host = ownedHosts.find((candidate) => candidate.id === entry.tabHost);
        if (!host || !user) {
          throw new Error("This machine must be paired to move the session.");
        }
        if (!project.shared) {
          const origin = ownedHosts.find((candidate) => candidate.id === project.hostId);
          const localProject = projectsByHost.get(
            `${project.hostId}:${project.projectId}`,
          );
          if (!origin || !localProject) {
            throw new Error("Could not find the project on its machine.");
          }
          await makeProjectShared(localProject, origin, user.email);
        }
        await ensureSharedProjectOnHost(
          project.projectId,
          host,
          user.email,
          approvedVisibility,
        );
      }
      if ((entry.project_id ?? null) !== nextProjectId) {
        try {
          await privateProjects.assign(entry.tabHost, entry.nativeId, nextProjectId);
        } finally {
          await Promise.all([
            queryClient.invalidateQueries({ queryKey: ["private", entry.tabHost] }),
            queryClient.invalidateQueries({ queryKey: ["shared-project"] }),
          ]);
        }
      }
      updateTodo(entry.tabHost, entry.nativeId, false);
    },
    onSettled: (_data, error, { group }) => {
      if (error instanceof ProjectHostLinkRequired) return;
      setPendingMove(null);
      if (group && "projectId" in group) {
        return Promise.all([
          queryClient.invalidateQueries({ queryKey: ["projects-explicit"] }),
          queryClient.invalidateQueries({ queryKey: ["project", group.projectId] }),
        ]);
      }
    },
    onError: (err, { tabId, group }) => {
      if (err instanceof ProjectHostLinkRequired && group && "projectId" in group) {
        setPendingMove({ tabId, group, link: err });
        return;
      }
      toast(`Could not update project: ${err.message}`, "error");
    },
  });

  useLiveSwitchHotkey(running, currentKey, { onSelect: select });
  return (
    <>
      <SessionTabs
        currentId={currentKey}
        singleRow={singleRow}
        orientation={orientation}
        side={side}
        showTodo
        items={() =>
          running.map((session) => {
            const label = privateSessionTitle(session);
            const displayLabel = session.stopUnconfirmed
              ? `Stop unconfirmed · ${label}`
              : label;
            const context = sessionContext(
              notifications,
              session.nativeId,
              session.tabHost,
            );
            const group = groupOf(session);
            return {
              id: session.id,
              context,
              label: displayLabel,
              hostLabel: session.hostLabel,
              tabHost: session.tabHost,
              group,
              projectLocked: isGuestHost(session.tabHost),
              agent: session.agent,
              cli_attached: true,
              readiness: session.readiness,
              cwd: session.cwd,
              isPrivate: true,
              title: tabTitle(
                displayLabel,
                session.cwd,
                true,
                context.attention.map(
                  (item) => `${notificationSender(item)}: ${item.message}`,
                ),
                projectGroupOf(session)?.name,
              ),
              close: {
                label: `End ${label}`,
                title: "End session",
                pending: false,
                run: () => void end(session.id),
              },
              onContext: (position) =>
                setContextTarget({
                  session: { ...session, id: session.nativeId },
                  hostId: session.tabHost,
                  ...position,
                }),
            };
          })
        }
        onSelect={select}
        onProjectMenu={(group, event) => {
          if (
            group.shared
              ? !projectLaunchHosts(group).length
              : isGuestHost(group.hostId)
          ) return;
          event.preventDefault();
          const trigger = event.currentTarget.querySelector("button");
          const bounds = trigger?.getBoundingClientRect();
          setProjectMenu({
            group,
            trigger,
            x: "clientX" in event ? event.clientX : (bounds?.left ?? 0),
            y: "clientY" in event ? event.clientY : (bounds?.bottom ?? 0),
          });
        }}
        canAssignAcrossHosts={canAssignAcrossHosts}
        onAssignGroup={async (tabId, group) => {
          const entry = resolve(tabId);
          if (!entry || moveSession.isPending) return;
          if (group && "projectId" in group && group.hostId !== entry.tabHost) {
            if (!canAssignAcrossHosts(entry.tabHost, group)) return;
            if (!group.shared) {
              setPendingMove({ tabId, group });
              return;
            }
          }
          await moveSession.mutateAsync({ tabId, group }).catch(() => undefined);
        }}
        onReorder={async (id, beforeId) => {
          const next = running
            .map((session) => session.id)
            .filter((value) => value !== id);
          const at = beforeId === null ? next.length : next.indexOf(beforeId);
          next.splice(at < 0 ? next.length : at, 0, id);
          localStorage.setItem(storageKey, JSON.stringify(next));
          setOrder(next);
        }}
      />
      {pendingMove?.link && (
        <ConfirmProjectHostLink
          link={pendingMove.link}
          saving={moveSession.isPending}
          onCancel={() => setPendingMove(null)}
          onConfirm={() =>
            moveSession.mutate({
              tabId: pendingMove.tabId,
              group: pendingMove.group,
              approvedVisibility:
                pendingMove.link?.project.visibility ?? "restricted",
            })
          }
        />
      )}
      {pendingMove && !pendingMove.link && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !moveSession.isPending) setPendingMove(null);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Use {pendingMove.group.name} across machines?</DialogTitle>
              <DialogDescription>
                The project name, description, colour and linked machines will
                be saved in a restricted project on the server. Sessions stay
                on their machines. You can invite people from the project page.
              </DialogDescription>
            </DialogHeader>
            <DialogFooter>
              <Button
                variant="ghost"
                disabled={moveSession.isPending}
                onClick={() => setPendingMove(null)}
              >
                Cancel
              </Button>
              <Button
                disabled={moveSession.isPending}
                onClick={() =>
                  moveSession.mutate({
                    tabId: pendingMove.tabId,
                    group: pendingMove.group,
                    approvedVisibility: "restricted",
                  })
                }
              >
                {moveSession.isPending ? "Moving…" : "Move session"}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
      {projectMenu && (
        <SessionActionsMenuFrame
          key={projectMenu.group.key}
          context={projectMenu}
          onOpenChange={(open) => {
            if (!open) setProjectMenu(null);
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            projectMenu.trigger?.focus();
          }}
        >
          <DropdownMenu.Item
            className={sessionMenuItemClass}
            disabled={startingProjectSession}
            onSelect={() => {
              const { group } = projectMenu;
              if (!group.shared) {
                void startInProject(group.hostId, group.projectId);
                return;
              }
              const hosts = projectLaunchHosts(group);
              if (hosts.length > 1) {
                setProjectHostPicker({ group, trigger: projectMenu.trigger });
              } else if (hosts[0]) {
                void startInProject(hosts[0].id, group.projectId);
              }
            }}
          >
            New session in project
          </DropdownMenu.Item>
        </SessionActionsMenuFrame>
      )}
      {projectHostPicker && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) setProjectHostPicker(null);
          }}
        >
          <DialogContent
            onCloseAutoFocus={(event) => {
              event.preventDefault();
              projectHostPicker.trigger?.focus();
            }}
          >
            <DialogHeader>
              <DialogTitle>
                New session in {projectHostPicker.group.name}
              </DialogTitle>
              <DialogDescription>
                Choose a machine to run the session.
              </DialogDescription>
            </DialogHeader>
            <div className="flex flex-col gap-2">
              {projectLaunchHosts(projectHostPicker.group).map((host) => (
                <Button
                  key={host.id}
                  variant="outline"
                  disabled={startingProjectSession}
                  onClick={() => {
                    setProjectHostPicker(null);
                    void startInProject(
                      host.id,
                      projectHostPicker.group.projectId,
                    );
                  }}
                >
                  {host.label}
                </Button>
              ))}
            </div>
          </DialogContent>
        </Dialog>
      )}
      {contextTarget && (
        <PrivateSessionActionsMenu
          key={contextTarget.session.id}
          session={contextTarget.session}
          hostId={contextTarget.hostId}
          context={contextTarget}
          onContextClose={() => setContextTarget(null)}
        >
          <DropdownMenu.Item
            className={sessionMenuItemClass}
            onSelect={() => {
              const { hostId, session } = contextTarget;
              updateTodo(hostId, session.id, !contextInTodo);
            }}
          >
            {contextInTodo ? "Remove from TODO" : "Move to TODO"}
          </DropdownMenu.Item>
        </PrivateSessionActionsMenu>
      )}
    </>
  );
}
