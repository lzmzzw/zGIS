import { useEffect, useRef, useState } from "react";
import {
  defaultBasemaps,
  loadBasemapPreferences,
  selectBasemap,
  serializeBasemapPreferences,
  type BasemapService,
} from "../basemaps";
import { api, desktop } from "../bridge";

export function useBasemapConfig(onError: (message: string) => void) {
  const [services, setServices] = useState<BasemapService[]>(defaultBasemaps);
  const [configReady, setConfigReady] = useState(false);
  const configQueue = useRef<Promise<unknown>>(Promise.resolve());
  const configError = useRef("");
  const configBlocked = useRef(false);
  const [basemap, setBasemap] = useState("osm");
  const [basemapVisible, setBasemapVisible] = useState(true);

  useEffect(() => {
    let disposed = false;
    const load = desktop
      ? api.preferences()
      : Promise.resolve(sessionStorage.getItem("zgis.basemaps"));
    load
      .then((raw) => {
        if (disposed || !raw) return;
        const value = loadBasemapPreferences(raw);
        setServices(value.services);
        setBasemap(value.selected);
        setBasemapVisible(value.visible);
      })
      .catch(() => {
        if (disposed) return;
        configBlocked.current = true;
        onError("底图配置加载失败，已保留原配置。");
      })
      .finally(() => {
        if (!disposed) setConfigReady(true);
      });
    return () => {
      disposed = true;
    };
  }, []);

  useEffect(() => {
    if (!configReady || configBlocked.current) return;
    const content = serializeBasemapPreferences(
      services,
      basemap,
      basemapVisible,
    );
    configQueue.current = configQueue.current
      .catch(() => {})
      .then(async () => {
        try {
          if (desktop) await api.savePreferences(content);
          else sessionStorage.setItem("zgis.basemaps", content);
          configError.current = "";
        } catch {
          configError.current = "底图配置保存失败，请重试后退出。";
          onError(configError.current);
        }
      });
  }, [services, basemap, basemapVisible, configReady]);

  function changeServices(next: BasemapService[]) {
    setServices(next);
    setBasemap(selectBasemap(next, basemap));
  }

  return {
    services,
    configReady,
    configQueue,
    configError,
    basemap,
    setBasemap,
    basemapVisible,
    setBasemapVisible,
    changeServices,
  };
}
