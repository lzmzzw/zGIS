import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { desktop } from "../bridge";
import { errorText, nativeTextTarget } from "../components/AppPrimitives";

export function useWindowChrome(onError: (message: string) => void) {
  const [windowMaximized, setWindowMaximized] = useState(false);

  useEffect(() => {
    const suppressBrowserMenu = (event: MouseEvent) => {
      if (event.target instanceof Element && !nativeTextTarget(event.target))
        event.preventDefault();
    };
    document.addEventListener("contextmenu", suppressBrowserMenu, true);
    return () =>
      document.removeEventListener("contextmenu", suppressBrowserMenu, true);
  }, []);

  useEffect(() => {
    // Escape closes the open picker before any enclosing settings page or menu.
    const pickerEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && document.querySelector("select:open"))
        event.stopPropagation();
    };
    document.addEventListener("keydown", pickerEscape, true);
    return () => document.removeEventListener("keydown", pickerEscape, true);
  }, []);

  useEffect(() => {
    if (!desktop) return;
    const appWindow = getCurrentWindow();
    let disposed = false;
    let revision = 0;
    let unlisten: (() => void) | undefined;
    const refresh = async () => {
      const currentRevision = ++revision;
      try {
        const maximized = await appWindow.isMaximized();
        if (!disposed && currentRevision === revision)
          setWindowMaximized(maximized);
      } catch (reason) {
        if (!disposed) onError(errorText(reason));
      }
    };
    void appWindow
      .onResized(() => void refresh())
      .then((stop) => {
        if (disposed) stop();
        else {
          unlisten = stop;
          void refresh();
        }
      })
      .catch((reason) => {
        if (!disposed) onError(errorText(reason));
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  return { windowMaximized };
}
