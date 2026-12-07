import { lazy, StrictMode, Suspense, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "./styles/theme.css";
import type { ResolvedTheme, ThemePreference } from "./types/quota";
import { isTauriRuntime } from "./transport/client";
import { useDesktopPreferences } from "./transport/useQuota";

const PillApp = lazy(() => import("./windows/PillApp").then((module) => ({ default: module.PillApp })));
const PopoverApp = lazy(() => import("./windows/PopoverApp").then((module) => ({ default: module.PopoverApp })));
const DashboardApp = lazy(() => import("./windows/DashboardApp").then((module) => ({ default: module.DashboardApp })));

const WEB_THEME_STORAGE_KEY = "ai-quota-theme";

function normalizeTheme(value: string | null | undefined): ThemePreference | null {
  if (value === "dark" || value === "light" || value === "system") return value;
  return null;
}

function readBrowserTheme(): ThemePreference {
  try {
    return normalizeTheme(window.localStorage.getItem(WEB_THEME_STORAGE_KEY)) ?? "system";
  } catch {
    return "system";
  }
}

function resolveRoute(): "pill" | "popover" | "dashboard" {
  const hash = window.location.hash.replace(/^#\/?/, "").toLowerCase();
  if (hash === "pill") return "pill";
  if (hash === "popover") return "popover";
  return "dashboard";
}

function AppRouter() {
  const [route, setRoute] = useState(resolveRoute);
  const desktop = isTauriRuntime();
  const preferences = useDesktopPreferences(true);
  const [webTheme, setWebTheme] = useState<ThemePreference>(readBrowserTheme);
  const [systemLight, setSystemLight] = useState(() => window.matchMedia("(prefers-color-scheme: light)").matches);

  const theme: ThemePreference = desktop
    ? (normalizeTheme(preferences?.theme) ?? "dark")
    : webTheme;
  const resolvedTheme: ResolvedTheme =
    theme === "light" || (theme === "system" && systemLight) ? "light" : "dark";

  useEffect(() => {
    const onHashChange = () => setRoute(resolveRoute());
    window.addEventListener("hashchange", onHashChange);
    return () => window.removeEventListener("hashchange", onHashChange);
  }, []);

  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: light)");
    const update = () => setSystemLight(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);

  useEffect(() => {
    document.documentElement.dataset.theme = resolvedTheme;
  }, [resolvedTheme]);

  const handleBrowserThemeChange = (next: ThemePreference) => {
    setWebTheme(next);
    try {
      window.localStorage.setItem(WEB_THEME_STORAGE_KEY, next);
    } catch {
      // Ignore storage failures in restricted browser environments.
    }
  };

  if (route === "pill") return <PillApp preferences={preferences} />;
  if (route === "popover") return <PopoverApp />;
  return (
    <DashboardApp
      resolvedTheme={resolvedTheme}
      browserTheme={webTheme}
      onBrowserThemeChange={handleBrowserThemeChange}
    />
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Suspense fallback={null}>
      <AppRouter />
    </Suspense>
  </StrictMode>,
);

