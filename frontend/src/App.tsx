import {
  Navigate,
  Route,
  Routes,
  useLocation,
  useNavigate,
  useParams,
} from "react-router-dom";
import * as React from "react";
import {
  saveHostLinkForLogin,
  takeHostLinkAfterLogin,
} from "./lib/hostLinkReturn";
import { AppShell } from "./components/AppShell";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { SessionList } from "./routes/SessionList";
import { SessionRoute } from "./routes/SessionRoute";
import { ProjectList } from "./routes/ProjectList";
import { ProjectDetail } from "./routes/ProjectDetail";
import { PrivateProjectDetail } from "./routes/PrivateProjectDetail";
import { Settings } from "./routes/Settings";
import { Login } from "./routes/Login";
import { HostLink } from "./routes/HostLink";
import { SharedSession } from "./routes/SharedSession";
import { SharedProject } from "./routes/SharedProject";
import {
  PrivateSessionList,
  PrivateSessionView,
} from "./routes/PrivateSessions";
import { ResetPassword } from "./routes/ResetPassword";
import { EmptyState, ErrorState, Spinner } from "./components/states";
import { useAuth } from "./lib/useAuth";
import { refreshLocalHost, useLocalHost } from "./lib/localHost";
import { useKeyboardInsetVar } from "./lib/useVisualViewport";
import { takeInterruptedClose } from "./lib/pendingClose";
import { useToast } from "./components/ui/toast";

function HostLinkSignIn() {
  const navigate = useNavigate();
  const { hash } = useLocation();
  React.useEffect(() => {
    saveHostLinkForLogin(hash);
    navigate("/login", { replace: true });
  }, [hash, navigate]);
  return <Spinner label="Opening sign in…" />;
}

const SESSION_AFTER_LOGIN = "conversations.session-after-login";

function SessionSignIn() {
  const { pathname, search, hash } = useLocation();
  const navigate = useNavigate();
  React.useEffect(() => {
    const target = pathname.startsWith("/shared/")
      ? pathname + search + hash
      : pathname + search;
    sessionStorage.setItem(SESSION_AFTER_LOGIN, target);
    navigate("/login", { replace: true });
  }, [pathname, search, hash, navigate]);
  return <Spinner label="Opening sign in…" />;
}

export default function App() {
  const { isLoading, authEnabled, user } = useAuth();
  const host = useLocalHost();
  const location = useLocation();
  const navigate = useNavigate();

  const { toast } = useToast();
  React.useEffect(() => {
    if (takeInterruptedClose()) {
      toast(
        "This page closed before a session stop could be confirmed. Check the host’s running sessions.",
        "error",
      );
    }
  }, [toast]);

  // Track the on-screen keyboard so fixed panels (e.g. the docked chat rail)
  // can sit above it on mobile instead of behind it. No-op on desktop.
  useKeyboardInsetVar();

  // When auth is on and nobody is signed in, gate the data routes behind /login.
  // When auth is off (authEnabled === false), everything is open as before.
  const needsLogin = authEnabled && !user;
  React.useEffect(() => {
    if (!isLoading && !needsLogin && !host.local && location.pathname === "/") {
      const hash = takeHostLinkAfterLogin();
      const session = sessionStorage.getItem(SESSION_AFTER_LOGIN);
      sessionStorage.removeItem(SESSION_AFTER_LOGIN);
      if (hash) {
        navigate({ pathname: "/host-link", hash }, { replace: true });
      } else if (
        session &&
        /^\/(?:(?:private|sessions|shared)\/[^/?#\\]+|shared\/project\/[^/?#\\]+)(?:\?[^#]*)?(?:#.*)?$/.test(
          session,
        )
      ) {
        navigate(session, { replace: true });
      }
    }
  }, [isLoading, needsLogin, host.local, location.pathname, navigate]);

  const protect = (el: React.ReactNode) =>
    needsLogin ? <Navigate to="/login" replace /> : el;

  return (
    <AppShell>
      {host.local && !host.authenticated ? (
        <div className="space-y-4">
          <ErrorState
            title="Connect this browser once"
            message="Run conversations open on this laptop to open an authorized browser tab. This browser will then remember access across restarts."
            onRetry={() => void refreshLocalHost()}
          />
          {host.error && (
            <p role="alert" className="text-center text-sm text-destructive">
              {host.error}
            </p>
          )}
        </div>
      ) : isLoading ? (
        <Spinner label="Loading…" />
      ) : (
        // Per-route net: a crash in one route renders a fallback inside the
        // shell (nav stays usable) and self-heals when the pathname changes.
        <ErrorBoundary
          resetKeys={[location.pathname]}
          title="This page crashed"
        >
          <Routes>
            <Route
              path="/login"
              element={host.local ? <Navigate to="/" replace /> : <Login />}
            />
            <Route
              path="/reset-password"
              element={
                host.local ? <Navigate to="/" replace /> : <ResetPassword />
              }
            />
            <Route
              path="/verify-email"
              element={host.local ? <Navigate to="/" replace /> : <ResetPassword key="verify-email" signup />}
            />
            <Route path="/" element={protect(<SessionList />)} />
            <Route
              path="/sessions/:id"
              element={
                needsLogin ? (
                  <SessionSignIn />
                ) : host.local ? (
                  <PrivateSessionView />
                ) : (
                  <SessionRoute />
                )
              }
            />
            {/* Legacy: live and stored share one URL now. Redirect old /live/:id
                links (bookmarks, copied URLs) to the unified session route. */}
            <Route path="/live/:id" element={<LiveRedirect />} />
            <Route path="/projects" element={protect(<ProjectList />)} />
            <Route
              path="/projects/private/:hostId/:projectId"
              element={protect(<PrivateProjectDetail />)}
            />
            <Route path="/projects/:id" element={protect(<ProjectDetail />)} />
            <Route path="/settings" element={protect(<Settings />)} />
            <Route
              path="/host-link"
              element={
                host.local ? (
                  <Navigate to="/settings" replace />
                ) : needsLogin ? (
                  <HostLinkSignIn />
                ) : (
                  <HostLink />
                )
              }
            />
            <Route path="/private" element={protect(<PrivateSessionList />)} />
            <Route
              path="/private/:id"
              element={needsLogin ? <SessionSignIn /> : <PrivateSessionView />}
            />
            <Route
              path="/shared/project/:id"
              element={needsLogin ? <SessionSignIn /> : <SharedProject />}
            />
            <Route
              path="/shared/:id"
              element={needsLogin ? <SessionSignIn /> : <SharedSession />}
            />
            <Route
              path="*"
              element={
                <EmptyState
                  title="Page not found"
                  message="That route doesn’t exist."
                />
              }
            />
          </Routes>
        </ErrorBoundary>
      )}
    </AppShell>
  );
}

/** Redirect a legacy `/live/:id` URL to the unified `/sessions/:id` route. */
function LiveRedirect() {
  const { id = "" } = useParams();
  return <Navigate to={`/sessions/${encodeURIComponent(id)}`} replace />;
}
