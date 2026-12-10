import {
  applyWebGLThematicColors,
  canUseWebGLRenderer,
  createLayerDisplayStyle,
  createWebGLFlatStyle,
  geometryDisplayStyle as style,
  MAX_WEBGL_LAYERS,
  supportsWebGL,
} from "./mapDisplayStyle";
import type { AnalysisFocus } from "./analysisLocation";
import { t, useLocale } from "./i18n";
import { memo, useEffect, useRef, useState } from "react";
import Map from "ol/Map";
import MapBrowserEvent from "ol/MapBrowserEvent";
import View from "ol/View";
import TileLayer from "ol/layer/Tile";
import VectorLayer from "ol/layer/Vector";
import WebGLVectorLayer from "ol/layer/WebGLVector";
import VectorSource from "ol/source/Vector";
import XYZ from "ol/source/XYZ";
import GeoJSON from "ol/format/GeoJSON";
import { defaults as defaultInteractions, Draw, Modify, MouseWheelZoom, Select, Snap, Translate } from "ol/interaction";
import Collection from "ol/Collection";
import LineString from "ol/geom/LineString";
import Polygon from "ol/geom/Polygon";
import Point from "ol/geom/Point";
import MultiPoint from "ol/geom/MultiPoint";
import {
  altKeyOnly,
  click,
  never,
  noModifierKeys,
  primaryAction,
} from "ol/events/condition";
import { unByKey } from "ol/Observable";
import type { EventsKey } from "ol/events";
import type { GeometryFunction } from "ol/interaction/Draw";
import { Fill, Stroke, Circle, Style } from "ol/style";
import { fromLonLat, toLonLat, transformExtent } from "ol/proj";
import { isEmpty as isEmptyExtent, createEmpty, extend } from "ol/extent";
import { defaults as defaultControls } from "ol/control";
import type Feature from "ol/Feature";
import type Geometry from "ol/geom/Geometry";
import type { DocumentLayer, GeoFeature } from "./domain/types";
import type { ViewportCommand } from "./mcpUiBridge";
import { scheduleMapFeatures, syncMapFeatures } from "./mapLayerSync";
import { validateXyzUrl, type BasemapService } from "./basemaps";
import {
  canFinishDraft,
  geometryVertices,
  preserveInsertedDimensions,
  prepareDrawnGeometry,
  type DrawDraft,
} from "./mapEditing";
export type { DrawDraft } from "./mapEditing";

export type Tool =
  "pan" | "select" | "modify" | "move" | "Point" | "LineString" | "Polygon";
interface Props {
  analysisFocus?: AnalysisFocus;
  services: BasemapService[];
  disabled?: boolean;
  editable?: boolean;
  theme: "light" | "dark";
  snapping: boolean;
  finishNonce: number;
  cancelNonce?: number;
  undoNodeNonce?: number;
  drawDraft?: DrawDraft | null;
  onDrawDraft?: (draft: DrawDraft | null) => void;
  onGestureState?: (active: boolean) => void;
  featureFitNonce: number;
  onNodeCount: (count: number) => void;
  layers: DocumentLayer[];
  activeId?: string;
  selectedId?: string;
  tool: Tool;
  basemap: string;
  basemapVisible: boolean;
  fitNonce: number;
  viewportCommand?: ViewportCommand;
  onSelect: (id?: string) => void;
  onEdit: (feature: GeoFeature, insert: boolean) => boolean | void;
  onPosition: (xy: number[]) => void;
  onBounds?: (bbox: number[]) => void;
  onContextMenu?: (context: {
    x: number;
    y: number;
    coordinate: number[];
    featureId?: string;
    returnFocus: HTMLElement;
  }) => void;
}
const format = new GeoJSON();
function fitExtent(map: Map | null, extent: number[] | null | undefined) {
  if (
    extent?.length === 4 &&
    extent.every(Number.isFinite) &&
    !isEmptyExtent(extent)
  )
    map?.getView().fit(extent, {
      padding: [60, 60, 60, 60],
      maxZoom: 16,
      duration: 200,
    });
}
type ManagedVectorLayer =
  | { kind: "canvas"; layer: VectorLayer<VectorSource>; source: VectorSource }
  | {
      kind: "webgl";
      layer: WebGLVectorLayer<VectorSource>;
      source: VectorSource;
    };

function MapView(props: Props) {
  const { locale } = useLocale();
  const element = useRef<HTMLDivElement>(null);
  const mapRef = useRef<Map | null>(null);
  const vectorRefs = useRef(
    new globalThis.Map<string, ManagedVectorLayer>(),
  );
  const tileRef = useRef<TileLayer | null>(null);
  const selectionRef = useRef<VectorLayer<VectorSource> | null>(null);
  const drawRef = useRef<Draw | null>(null);
  const selectedFeatures = useRef(new Collection<Feature<Geometry>>());
  const gestureRef = useRef(false);
  const pointerDownTime = useRef<number | undefined>(undefined);
  const suppressedSelectionTime = useRef<number | undefined>(undefined);
  const draftRef = useRef<DrawDraft | null>(null);
  const finishDrawingRef = useRef<(() => void) | null>(null);
  const cancelGestureRef = useRef<(() => void) | null>(null);
  const geometryRefs = useRef(
    new WeakMap<Feature<Geometry>, GeoFeature["geometry"]>(),
  );
  const syncJobs = useRef(new globalThis.Map<string, { features: GeoFeature[]; cancel: () => void }>());
  const fitAfterSync = useRef(new Set<string>());
  const featureFitAfterSync = useRef<{ layerId: string; featureId: string } | undefined>(undefined);
  const viewportCommandAfterSync = useRef<ViewportCommand | undefined>(undefined);
  const [syncing, setSyncing] = useState(false);
  const current = useRef(props);
  current.current = props;
  const syncSelection = (id: string | undefined) => {
    if (gestureRef.current) return;
    const entry = vectorRefs.current.get(current.current.activeId ?? "");
    const feature = entry?.layer.getVisible()
      ? entry.source.getFeatureById(id ?? "")
      : null;
    const collection = selectedFeatures.current;
    if (collection.item(0) !== feature || collection.getLength() > 1) {
      collection.clear();
      if (feature) collection.push(feature);
    }
    const source = selectionRef.current?.getSource();
    if (source && source.getFeatures()[0] !== feature) {
      source.clear();
      if (feature) source.addFeature(feature);
    }
    selectionRef.current?.changed();
  };
  const syncAnalysisFocus = () => {
    const { analysisFocus: focus, activeId, selectedId } = current.current;
    if (!focus || focus.layerId !== activeId) { syncSelection(selectedId); return; }
    const source = vectorRefs.current.get(focus.layerId)?.source;
    const features = focus.featureIds.flatMap(id => {
      const feature = source?.getFeatureById(id);
      return feature ? [feature] : [];
    });
    const overlay = selectionRef.current?.getSource();
    overlay?.clear();
    overlay?.addFeatures(features);
    if (focus.fit) {
      const extent = createEmpty();
      for (const feature of features) {
        const box = feature.getGeometry()?.getExtent();
        if (box?.every(Number.isFinite)) extend(extent, box);
      }
      fitExtent(mapRef.current, extent);
    }
  };
  const executeViewportCommand = (command: ViewportCommand) => {
    if (
      command.bbox &&
      command.bbox.length === 4 &&
      command.bbox.every(Number.isFinite)
    ) {
      const [rawWest, rawSouth, rawEast, rawNorth] = command.bbox;
      const west = Math.max(-180, Math.min(180, rawWest));
      const east = Math.max(-180, Math.min(180, rawEast));
      const south = Math.max(-85.05112878, Math.min(85.05112878, rawSouth));
      const north = Math.max(-85.05112878, Math.min(85.05112878, rawNorth));
      const extent = transformExtent(
        [west, south, east, north],
        "EPSG:4326",
        "EPSG:3857",
      );
      fitExtent(mapRef.current, extent);
      return;
    }
    if (command.featureIds?.length) {
      const targetLayerId = command.layerId ?? current.current.activeId ?? "";
      if (!targetLayerId) return;
      if (syncJobs.current.has(targetLayerId)) {
        viewportCommandAfterSync.current = command;
        return;
      }
      const source = vectorRefs.current.get(targetLayerId)?.source;
      if (!source) return;
      const extent = createEmpty();
      for (const id of command.featureIds) {
        const box = source.getFeatureById(id)?.getGeometry()?.getExtent();
        if (box?.every(Number.isFinite)) extend(extent, box);
      }
      fitExtent(mapRef.current, extent);
      return;
    }
    if (command.layerId) {
      if (syncJobs.current.has(command.layerId)) {
        viewportCommandAfterSync.current = command;
        return;
      }
      const source = vectorRefs.current.get(command.layerId)?.source;
      if (source && !source.isEmpty()) fitExtent(mapRef.current, source.getExtent());
      return;
    }
    const extent = createEmpty();
    for (const item of current.current.layers) {
      if (!item.visible) continue;
      const source = vectorRefs.current.get(item.id)?.source;
      if (source && !source.isEmpty()) {
        const box = source.getExtent();
        if (box && box.every(Number.isFinite)) extend(extent, box);
      }
    }
    fitExtent(mapRef.current, extent);
  };
  useEffect(() => {
    const base = new TileLayer();
    base.setZIndex(0);
    tileRef.current = base;
    const map = new Map({
      target: element.current!,
      layers: [base],
      controls: defaultControls({ rotate: false, attribution: false }),
      // Wheel zoom follows the pointer without taking keyboard focus from panels.
      interactions: defaultInteractions({ onFocusOnly: true, mouseWheelZoom: false })
        .extend([new MouseWheelZoom({ onFocusOnly: false })]),
      view: new View({ center: fromLonLat([104, 34]), zoom: 4 }),
    });
    mapRef.current = map;
    const selectionBaseCache = new globalThis.Map<string, Style>();
    const selectionVertexCache = new globalThis.Map<string, Circle>();
    const selection = new VectorLayer({
      source: new VectorSource(),
      style: (feature) => {
        const active = current.current.layers.find(
          (item) => item.id === current.current.activeId,
        );
        const accent = current.current.theme === "dark" ? "#78a8ff" : "#3e73d8";
        const baseColor = active?.color ?? accent;
        const strokeWidth = active?.strokeWidth ?? 2;
        const pointRadius = active?.pointRadius ?? 5;
        const baseKey = `${baseColor}|${accent}|${strokeWidth}|${pointRadius}`;
        let baseStyle = selectionBaseCache.get(baseKey);
        if (!baseStyle) {
          if (selectionBaseCache.size >= 32) selectionBaseCache.clear();
          baseStyle = style(
            baseColor,
            true,
            accent,
            strokeWidth,
            undefined,
            undefined,
            pointRadius,
          );
          selectionBaseCache.set(baseKey, baseStyle);
        }
        const styles = [baseStyle];
        if (current.current.editable && current.current.tool === "modify") {
          const geometry = feature.getGeometry();
          let vertexImage = selectionVertexCache.get(accent);
          if (!vertexImage) {
            vertexImage = new Circle({
              radius: 6,
              fill: new Fill({ color: "#ffffff" }),
              stroke: new Stroke({ color: accent, width: 3 }),
            });
            selectionVertexCache.set(accent, vertexImage);
          }
          styles.push(
            new Style({
              geometry: geometry
                ? new MultiPoint(
                    geometryVertices(
                      format.writeGeometryObject(geometry as Geometry),
                    ),
                  )
                : undefined,
              image: vertexImage,
            }),
          );
        }
        return styles;
      },
    });
    selection.setZIndex(1000000);
    map.addLayer(selection);
    selectionRef.current = selection;
    const pointerDown = (event: PointerEvent) => {
      // A panel resize may precede OL's next render. Refresh the pixel transform
      // before Draw/Translate interpret this pointer using the previous frame.
      const size = map.getSize();
      map.updateSize();
      const updatedSize = map.getSize();
      if (size?.[0] !== updatedSize?.[0] || size?.[1] !== updatedSize?.[1])
        map.renderSync();
      pointerDownTime.current = event.timeStamp;
      suppressedSelectionTime.current = undefined;
      element.current?.focus({ preventScroll: true });
    };
    map.getViewport().addEventListener("pointerdown", pointerDown, true);
    let positionFrame = 0;
    let pointerCoordinate: number[];
    map.on("pointermove", (event) => {
      pointerCoordinate = event.coordinate;
      if (!positionFrame)
        positionFrame = requestAnimationFrame(() => {
          positionFrame = 0;
          current.current.onPosition(toLonLat(pointerCoordinate));
        });
    });
    map.on("dblclick", (event) => {
      const active = vectorRefs.current.get(current.current.activeId ?? "")?.layer;
      const feature = map.forEachFeatureAtPixel(
        event.pixel,
        (candidate) => candidate,
        { layerFilter: (layer) => layer === active },
      );
      const geometry = feature?.getGeometry();
      if (
        geometry &&
        !current.current.disabled &&
        current.current.tool === "select"
      ) {
        current.current.onSelect(feature?.getId()?.toString());
        fitExtent(map, geometry.getExtent());
        event.preventDefault();
        return false;
      }
    });
    map.on("moveend", () => {
      const bbox = transformExtent(
        map.getView().calculateExtent(map.getSize()),
        "EPSG:3857",
        "EPSG:4326",
      );
      current.current.onBounds?.([
        Math.max(-180, bbox[0]),
        Math.max(-85, bbox[1]),
        Math.min(180, bbox[2]),
        Math.min(85, bbox[3]),
      ]);
    });
    const resize = new ResizeObserver(() => {
      map.updateSize();
      map.renderSync();
    });
    resize.observe(element.current!);
    return () => {
      for (const job of syncJobs.current.values()) job.cancel();
      syncJobs.current.clear();
      fitAfterSync.current.clear();
      resize.disconnect();
      cancelAnimationFrame(positionFrame);
      map.getViewport().removeEventListener("pointerdown", pointerDown, true);
      for (const entry of vectorRefs.current.values()) {
        map.removeLayer(entry.layer);
        entry.source.clear();
        entry.layer.dispose();
      }
      vectorRefs.current.clear();
      selectionRef.current?.getSource()?.clear();
      selectionRef.current?.dispose();
      selectionRef.current = null;
      map.setTarget(undefined);
      map.dispose();
      mapRef.current = null;
      selectedFeatures.current.clear();
    };
  }, []);
  useEffect(() => {
    for (const [selector, label] of [
      [".ol-zoom-in", "放大"],
      [".ol-zoom-out", "缩小"],
    ]) {
      const button =
        element.current?.querySelector<HTMLButtonElement>(selector);
      if (button) {
        button.title = t(label);
        button.setAttribute("aria-label", t(label));
      }
    }
  }, [locale]);
  const activeBasemapService = props.services.find(
    (item) => item.id === props.basemap && item.enabled !== false,
  );
  const activeBasemapUrl =
    activeBasemapService?.url && validateXyzUrl(activeBasemapService.url)
      ? activeBasemapService.url
      : "";
  const activeBasemapAttribution = activeBasemapService?.attribution;
  const activeBasemapMaxZoom = activeBasemapService?.maxZoom;
  useEffect(() => {
    const base = tileRef.current!;
    base.setSource(
      activeBasemapUrl
        ? new XYZ({
            url: activeBasemapUrl,
            attributions: activeBasemapAttribution,
            maxZoom: activeBasemapMaxZoom,
          })
        : null,
    );
  }, [activeBasemapUrl, activeBasemapAttribution, activeBasemapMaxZoom]);
  useEffect(() => {
    tileRef.current?.setVisible(
      props.basemapVisible && Boolean(activeBasemapUrl),
    );
  }, [props.basemapVisible, activeBasemapUrl]);
  useEffect(() => {
    const map = mapRef.current!;
    const layerIds = new Set(props.layers.map((item) => item.id));
    for (const [id, entry] of vectorRefs.current)
      if (!layerIds.has(id)) {
        syncJobs.current.get(id)?.cancel();
        syncJobs.current.delete(id);
        fitAfterSync.current.delete(id);
        map.removeLayer(entry.layer);
        entry.source.clear();
        entry.layer.dispose();
        vectorRefs.current.delete(id);
      }

    // Prioritize the largest visible eligible layers within the WebGL context budget.
    const webglSupported = supportsWebGL();
    const webglLayerIds = new Set<string>();
    if (webglSupported) {
      const eligible = props.layers
        .filter((item) => {
          if (!item.visible) return false;
          const isActiveEditable = Boolean(
            props.editable && item.id === props.activeId,
          );
          return canUseWebGLRenderer(item, isActiveEditable, webglSupported);
        })
        .sort((a, b) => b.features.length - a.features.length);
      for (const item of eligible.slice(0, MAX_WEBGL_LAYERS)) {
        webglLayerIds.add(item.id);
      }
    }

    // Release downgraded WebGL layers first so active WebGL contexts never exceed MAX_WEBGL_LAYERS.
    for (const item of props.layers) {
      const existing = vectorRefs.current.get(item.id);
      if (existing && existing.kind === "webgl" && !webglLayerIds.has(item.id)) {
        const reuseSource = existing.source;
        const prevDataRef = existing.layer.get("dataRef");
        existing.layer.setSource(null);
        map.removeLayer(existing.layer);
        existing.layer.dispose();
        applyWebGLThematicColors(
          { ...item, categorizedStyle: undefined, graduatedStyle: undefined },
          reuseSource.getFeatures(),
        );
        const canvasLayer = new VectorLayer({ source: reuseSource });
        canvasLayer.set("dataRef", prevDataRef);
        map.addLayer(canvasLayer);
        vectorRefs.current.set(item.id, {
          kind: "canvas",
          layer: canvasLayer,
          source: reuseSource,
        });
      }
    }

    props.layers.forEach((item, index) => {
      const desiredKind: ManagedVectorLayer["kind"] = webglLayerIds.has(item.id)
        ? "webgl"
        : "canvas";
      const styleKey = JSON.stringify([
        item.color,
        item.fillColor,
        item.strokeColor,
        item.fillOpacity,
        item.pointRadius,
        item.linePattern,
        item.strokeWidth,
        item.categorizedStyle,
        item.graduatedStyle,
        item.labels,
      ]);

      let entry = vectorRefs.current.get(item.id);
      if (!entry) {
        const source = new VectorSource();
        if (desiredKind === "webgl") {
          const webglLayer = new WebGLVectorLayer({
            source,
            style: createWebGLFlatStyle(item),
            disableHitDetection: false,
          });
          webglLayer.set("styleKey", styleKey);
          map.addLayer(webglLayer);
          entry = { kind: "webgl", layer: webglLayer, source };
        } else {
          const canvasLayer = new VectorLayer({ source });
          map.addLayer(canvasLayer);
          entry = { kind: "canvas", layer: canvasLayer, source };
        }
        vectorRefs.current.set(item.id, entry);
      } else if (entry.kind !== desiredKind && desiredKind === "webgl") {
        const reuseSource = entry.source;
        const prevDataRef = entry.layer.get("dataRef");
        entry.layer.setSource(null);
        map.removeLayer(entry.layer);
        entry.layer.dispose();
        applyWebGLThematicColors(item, reuseSource.getFeatures());
        const webglLayer = new WebGLVectorLayer({
          source: reuseSource,
          style: createWebGLFlatStyle(item),
          disableHitDetection: false,
        });
        webglLayer.set("dataRef", prevDataRef);
        webglLayer.set("styleKey", styleKey);
        map.addLayer(webglLayer);
        entry = { kind: "webgl", layer: webglLayer, source: reuseSource };
        vectorRefs.current.set(item.id, entry);
      }

      const source = entry.source;
      const prevDataRef = entry.layer.get("dataRef");
      entry.layer.setVisible(
        item.visible && !(syncJobs.current.has(item.id) && !prevDataRef),
      );
      entry.layer.setOpacity(item.opacity ?? 1);
      if (entry.kind === "canvas") {
        entry.layer.setDeclutter(item.labels ? "zgis-labels" : false);
      }
      entry.layer.setZIndex(props.layers.length - index + 10);

      const pending = syncJobs.current.get(item.id);
      let syncedSynchronously = false;
      if (
        (pending && pending.features !== item.features) ||
        (!pending && prevDataRef !== item.features)
      ) {
        pending?.cancel();
        syncJobs.current.delete(item.id);
        if (item.features.length <= 2000) {
          syncMapFeatures(source, item.features, geometryRefs.current, gestureRef.current);
          entry.layer.set("dataRef", item.features);
          syncedSynchronously = true;
        } else {
          if (!prevDataRef) entry.layer.setVisible(false);
          const cancel = scheduleMapFeatures(
            source,
            item.features,
            geometryRefs.current,
            () => {
              const latestEntry = vectorRefs.current.get(item.id);
              const latestItem = current.current.layers.find(
                (candidate) => candidate.id === item.id,
              );
              if (!latestEntry || latestEntry.source !== source) return;
              latestEntry.layer.set("dataRef", item.features);
              if (latestEntry.kind === "webgl" && latestItem) {
                if (applyWebGLThematicColors(latestItem, source.getFeatures())) {
                  source.changed();
                }
              }
              latestEntry.layer.setVisible(latestItem?.visible ?? false);
              syncJobs.current.delete(item.id);
              setSyncing(syncJobs.current.size > 0);
              syncSelection(current.current.selectedId);
              if (
                fitAfterSync.current.delete(item.id) &&
                current.current.activeId === item.id
              )
                fitExtent(mapRef.current, source.getExtent());
              const pendingFeature = featureFitAfterSync.current;
              if (pendingFeature?.layerId === item.id) {
                featureFitAfterSync.current = undefined;
                if (
                  current.current.activeId === item.id &&
                  current.current.selectedId === pendingFeature.featureId
                ) {
                  const geometry = source
                    .getFeatureById(pendingFeature.featureId)
                    ?.getGeometry();
                  if (geometry) fitExtent(mapRef.current, geometry.getExtent());
                }
              }
              syncAnalysisFocus();
              const pendingViewport = viewportCommandAfterSync.current;
              if (
                pendingViewport &&
                (pendingViewport.layerId ?? current.current.activeId) === item.id
              ) {
                viewportCommandAfterSync.current = undefined;
                executeViewportCommand(pendingViewport);
              }
            },
            () => gestureRef.current,
          );
          syncJobs.current.set(item.id, { features: item.features, cancel });
        }
      }

      const dataChanged = prevDataRef !== item.features;
      const needsStyleUpdate =
        entry.layer.get("styleKey") !== styleKey ||
        ((item.categorizedStyle || item.graduatedStyle || item.labels) &&
          dataChanged) ||
        (entry.kind === "webgl" &&
          Boolean(item.strokeColor && item.strokeColor !== item.color) &&
          dataChanged);
      if (needsStyleUpdate) {
        if (entry.kind === "webgl") {
          applyWebGLThematicColors(item, source.getFeatures());
          entry.layer.setStyle(createWebGLFlatStyle(item));
        } else {
          entry.layer.setStyle(createLayerDisplayStyle(item));
        }
        entry.layer.set("styleKey", styleKey);
      } else if (syncedSynchronously && entry.kind === "webgl") {
        if (applyWebGLThematicColors(item, source.getFeatures())) {
          source.changed();
        }
      }
    });
    setSyncing(syncJobs.current.size > 0);
    syncSelection(current.current.selectedId);
  }, [props.layers, props.activeId, props.editable]);
  useEffect(() => {
    syncSelection(current.current.selectedId);
  }, [props.selectedId, props.activeId, props.theme]);
  useEffect(() => {
    if (props.activeId && syncJobs.current.has(props.activeId)) {
      fitAfterSync.current.add(props.activeId);
      return;
    }
    const source = vectorRefs.current.get(props.activeId ?? "")?.source;
    const extent = source?.getExtent();
    if (source && !source.isEmpty() && extent)
      fitExtent(mapRef.current, extent);
  }, [props.fitNonce]);
  useEffect(() => {
    if (!props.featureFitNonce) return;
    if (props.activeId && props.selectedId && syncJobs.current.has(props.activeId)) {
      featureFitAfterSync.current = { layerId: props.activeId, featureId: props.selectedId };
      return;
    }
    const feature = vectorRefs.current
      .get(props.activeId ?? "")
      ?.source.getFeatureById(props.selectedId ?? "");
    const geometry = feature?.getGeometry();
    if (geometry) fitExtent(mapRef.current, geometry.getExtent());
  }, [props.featureFitNonce]);
  useEffect(() => {
    if (props.viewportCommand?.nonce) {
      executeViewportCommand(props.viewportCommand);
    }
  }, [props.viewportCommand?.nonce]);
  useEffect(() => { syncAnalysisFocus(); }, [props.analysisFocus, props.activeId, props.layers]);
  useEffect(() => {
    if (props.finishNonce) finishDrawingRef.current?.();
  }, [props.finishNonce]);
  useEffect(() => {
    if (!props.cancelNonce) return;
    drawRef.current?.abortDrawing();
    cancelGestureRef.current?.();
  }, [props.cancelNonce]);
  useEffect(() => {
    if (props.undoNodeNonce) drawRef.current?.removeLastPoint();
  }, [props.undoNodeNonce]);
  useEffect(() => {
    const map = mapRef.current!;
    const entry = vectorRefs.current.get(props.activeId ?? "");
    if (!entry || props.disabled) return;
    const keys: EventsKey[] = [];
    const interactions: (Draw | Modify | Select | Snap | Translate)[] = [];
    const snapshots = new globalThis.Map<
      Feature<Geometry>,
      { geometry: Geometry; insertion: number[] }
    >();
    let disposed = false;
    let gestureEvent: MapBrowserEvent | null = null;
    const collection = selectedFeatures.current;
    const isActiveLayer = (candidate: unknown) =>
      candidate === vectorRefs.current.get(current.current.activeId ?? "")?.layer;
    const select = new Select({
      features: collection,
      condition: (event) =>
        click(event) &&
        !gestureRef.current &&
        !event.originalEvent.altKey &&
        event.originalEvent.timeStamp !== suppressedSelectionTime.current,
      layers: isActiveLayer,
      style: null,
      hitTolerance: 12,
      toggleCondition: never,
    });
    interactions.push(select);
    select.setActive(
      props.tool === "select" ||
        props.tool === "modify" ||
        props.tool === "move",
    );
    keys.push(
      select.on("select", () => {
        const id = collection.item(0)?.getId()?.toString();
        syncSelection(id);
        current.current.onSelect(id);
      }),
    );
    const edited = (feature: Feature<Geometry>, insert: boolean) => {
      const active = current.current.layers.find(
        (item) => item.id === current.current.activeId,
      );
      const raw = format.writeFeatureObject(feature, {
        featureProjection: "EPSG:3857",
        dataProjection: "EPSG:4326",
      });
      if (insert && raw.geometry) {
        raw.geometry = prepareDrawnGeometry(
          raw.geometry,
          active?.features.map((feature) => feature.geometry) ?? [],
        );
      }
      return current.current.onEdit(
        {
          id: insert ? crypto.randomUUID() : String(feature.getId()),
          geometry: raw.geometry ?? null,
          properties: insert
            ? (raw.properties ?? {})
            : (active?.features.find(
                (item) => item.id === String(feature.getId()),
              )?.properties ?? {}),
        },
        insert,
      );
    };
    const beginGesture = (
      features: Collection<Feature<Geometry>>,
      event: MapBrowserEvent,
    ) => {
      gestureEvent = event;
      suppressedSelectionTime.current = pointerDownTime.current;
      gestureRef.current = true;
      for (const feature of features.getArray()) {
        const geometry = feature.getGeometry();
        if (geometry)
          snapshots.set(feature, {
            geometry: geometry.clone(),
            insertion: event.coordinate.slice(),
          });
      }
      current.current.onGestureState?.(true);
    };
    const endGesture = (features: Collection<Feature<Geometry>>) => {
      try {
        for (const feature of features.getArray()) {
          const snapshot = snapshots.get(feature);
          const geometry = feature.getGeometry();
          if (!snapshot || !geometry) continue;
          const before = format.writeGeometryObject(snapshot.geometry);
          const after = format.writeGeometryObject(geometry);
          const repaired = preserveInsertedDimensions(
            before,
            after,
            snapshot.insertion,
          );
          if (JSON.stringify(before) === JSON.stringify(repaired)) continue;
          if (JSON.stringify(after) !== JSON.stringify(repaired))
            feature.setGeometry(format.readGeometry(repaired));
          try {
            if (edited(feature, false) === false)
              feature.setGeometry(snapshot.geometry);
          } catch (error) {
            feature.setGeometry(snapshot.geometry);
            throw error;
          }
        }
      } finally {
        snapshots.clear();
        gestureEvent = null;
        gestureRef.current = false;
        current.current.onGestureState?.(false);
      }
    };
    if (props.editable && props.tool === "modify") {
      const modifyStyleCache = new globalThis.Map<string, Style>();
      const modify = new Modify({
        features: collection,
        pixelTolerance: 12,
        condition: (event) =>
          primaryAction(event) && (noModifierKeys(event) || altKeyOnly(event)),
        insertVertexCondition: noModifierKeys,
        // 使用即时 click，避免 OL 插点后的 singleclick 抑制吞掉下一次 Alt 删除。
        deleteCondition: (event) => altKeyOnly(event) && click(event),
        style: (feature) => {
          const existing = Boolean(feature.get("existing"));
          const color = current.current.theme === "dark" ? "#78a8ff" : "#3e73d8";
          const key = `${existing ? 1 : 0}|${color}`;
          let cached = modifyStyleCache.get(key);
          if (!cached) {
            cached = new Style({
              image: new Circle({
                radius: existing ? 7 : 5,
                fill: new Fill({ color: "#ffffff" }),
                stroke: new Stroke({ color, width: 3 }),
              }),
            });
            modifyStyleCache.set(key, cached);
          }
          return cached;
        },
      });
      keys.push(
        modify.on("modifystart", (event) =>
          beginGesture(event.features, event.mapBrowserEvent),
        ),
      );
      keys.push(modify.on("modifyend", (event) => endGesture(event.features)));
      interactions.push(modify);
    } else if (props.editable && props.tool === "move") {
      const translate = new Translate({
        layers: isActiveLayer,
        hitTolerance: 12,
        condition: (event) => primaryAction(event) && noModifierKeys(event),
      });
      keys.push(
        translate.on("translatestart", (event) => {
          const feature = event.features.item(0);
          syncSelection(feature?.getId()?.toString());
          current.current.onSelect(feature?.getId()?.toString());
          beginGesture(event.features, event.mapBrowserEvent);
        }),
      );
      keys.push(
        translate.on("translateend", (event) => endGesture(event.features)),
      );
      interactions.push(translate);
    } else if (
      props.editable &&
      (props.tool === "Point" ||
        props.tool === "LineString" ||
        props.tool === "Polygon")
    ) {
      const drawType = props.tool;
      let lastDraft = "";
      let finishing = false;
      const publishDraft = (coordinates: number[][]) => {
        if (disposed || finishing || drawType === "Point") return;
        const draft: DrawDraft | null = coordinates.length
          ? {
              type: drawType,
              coordinates: coordinates.map((coordinate) =>
                toLonLat(coordinate),
              ),
            }
          : null;
        draftRef.current = draft;
        const serialized = JSON.stringify(draft);
        if (serialized === lastDraft) return;
        lastDraft = serialized;
        current.current.onNodeCount(coordinates.length);
        current.current.onDrawDraft?.(draft);
      };
      const geometryFunction: GeometryFunction = (coordinates, geometry) => {
        if (drawType === "Point") {
          const point = geometry instanceof Point ? geometry : new Point([]);
          point.setCoordinates(coordinates as number[]);
          return point;
        }
        const nodes =
          drawType === "Polygon"
            ? (coordinates as number[][][])[0]
            : (coordinates as number[][]);
        // finishDrawing 清空 overlay 后会再次调用此函数，此时 nodes 已无 hover 点。
        if (
          !geometry ||
          drawRef.current?.getOverlay().getSource()?.getFeatures().length
        )
          publishDraft(nodes.slice(0, -1));
        if (drawType === "Polygon") {
          const polygon =
            geometry instanceof Polygon ? geometry : new Polygon([]);
          polygon.setCoordinates(nodes.length ? [[...nodes, nodes[0]]] : []);
          return polygon;
        }
        const line =
          geometry instanceof LineString ? geometry : new LineString([]);
        line.setCoordinates(nodes);
        return line;
      };
      const draw = new Draw({
        type: drawType,
        stopClick: true,
        freehandCondition: never,
        geometryFunction,
      });
      drawRef.current = draw;
      const resetNodes = () => {
        if (disposed) return;
        draftRef.current = null;
        lastDraft = "null";
        current.current.onNodeCount(0);
        current.current.onDrawDraft?.(null);
      };
      keys.push(
        draw.on("drawend", (event) => {
          const previous = draftRef.current;
          resetNodes();
          if (edited(event.feature, true) === false && previous) {
            const wasFinishing = finishing;
            finishing = false;
            try {
              draw.appendCoordinates(
                previous.coordinates.map((coordinate) =>
                  fromLonLat(coordinate),
                ),
              );
            } finally {
              finishing = wasFinishing;
            }
          }
        }),
      );
      keys.push(draw.on("drawabort", resetNodes));
      finishDrawingRef.current = () => {
        if (!canFinishDraft(draftRef.current)) return;
        finishing = true;
        try {
          draw.finishDrawing();
        } finally {
          finishing = false;
        }
      };
      interactions.push(draw);
    }
    if (props.editable && props.snapping && props.tool !== "pan")
      interactions.push(new Snap({ source: entry.source }));
    interactions.forEach((item) => map.addInteraction(item));
    const initialDraft = current.current.drawDraft;
    if (
      drawRef.current &&
      initialDraft?.type === props.tool &&
      initialDraft.coordinates.length
    ) {
      drawRef.current.appendCoordinates(
        initialDraft.coordinates.map((coordinate) => fromLonLat(coordinate)),
      );
    }
    const cancelGesture = () => {
      if (!gestureRef.current) return;
      const originalEvent = gestureEvent;
      for (const [feature, snapshot] of snapshots)
        feature.setGeometry(snapshot.geometry);
      const interaction = interactions.find(
        (item) => item instanceof Modify || item instanceof Translate,
      );
      if (interaction && originalEvent) {
        // 通过公开的事件入口结束拖动，避免停用后遗留 OL 的 down/up 序列。
        const pointerUp = new MapBrowserEvent(
          "pointerup",
          map,
          originalEvent.originalEvent,
          false,
          undefined,
          [],
        );
        pointerUp.coordinate = originalEvent.coordinate;
        pointerUp.pixel = originalEvent.pixel;
        interaction.handleEvent(pointerUp);
      }
      snapshots.clear();
      gestureEvent = null;
      if (gestureRef.current) current.current.onGestureState?.(false);
      gestureRef.current = false;
      // Restore the hit-detection frame before a new pointerdown can hit the old position.
      map.renderSync();
    };
    cancelGestureRef.current = cancelGesture;
    selectionRef.current?.changed();
    return () => {
      disposed = true;
      unByKey(keys);
      for (const [feature, snapshot] of snapshots)
        feature.setGeometry(snapshot.geometry);
      snapshots.clear();
      if (gestureRef.current) current.current.onGestureState?.(false);
      gestureRef.current = false;
      drawRef.current?.abortDrawing();
      drawRef.current = null;
      finishDrawingRef.current = null;
      cancelGestureRef.current = null;
      interactions.forEach((item) => map.removeInteraction(item));
      interactions.forEach((item) => item.dispose());
    };
  }, [
    props.activeId,
    props.tool,
    props.disabled,
    props.editable,
    props.snapping,
  ]);
  return (
    <div
      className={`map-surface ${props.tool === "pan" ? "pan-mode" : ""} ${props.editable ? "editing-mode" : ""} ${props.tool === "move" ? "move-mode" : ""} ${props.tool === "modify" ? "vertex-mode" : ""}`}
      ref={element}
      aria-label={t("地理数据地图")}
      aria-busy={syncing}
      tabIndex={0}
      onContextMenu={(event) => {
        if ((event.target as Element).closest(".ol-control")) return;
        event.preventDefault();
        event.stopPropagation();
        const map = mapRef.current;
        if (!map) return;
        const pixel = map.getEventPixel(event.nativeEvent);
        const active = vectorRefs.current.get(current.current.activeId ?? "")?.layer;
        const feature = active?.getVisible()
          ? map.forEachFeatureAtPixel(pixel, (candidate) => candidate, {
              layerFilter: (layer) => layer === active,
              hitTolerance: 5,
            })
          : undefined;
        props.onContextMenu?.({
          x: event.clientX,
          y: event.clientY,
          coordinate: toLonLat(map.getCoordinateFromPixel(pixel)),
          featureId: feature?.getId()?.toString(),
          returnFocus: event.currentTarget,
        });
      }}
      onKeyDown={(event) => {
        if (
          (event.target as Element).closest(
            "input,textarea,select,button,[contenteditable=true]",
          )
        )
          return;
        if (
          props.editable &&
          !props.disabled &&
          !event.ctrlKey &&
          !event.metaKey &&
          !event.altKey
        ) {
          if (event.key === "Enter" && drawRef.current) {
            event.preventDefault();
            event.stopPropagation();
            finishDrawingRef.current?.();
            return;
          }
          if (
            event.key === "Escape" &&
            (draftRef.current || gestureRef.current)
          ) {
            event.preventDefault();
            event.stopPropagation();
            drawRef.current?.abortDrawing();
            cancelGestureRef.current?.();
            return;
          }
          if (event.key === "Backspace" && drawRef.current) {
            event.preventDefault();
            event.stopPropagation();
            drawRef.current.removeLastPoint();
            return;
          }
        }
        if (
          event.target !== event.currentTarget ||
          !(
            event.key === "ContextMenu" ||
            (event.shiftKey && event.key === "F10")
          )
        )
          return;
        event.preventDefault();
        const map = mapRef.current;
        const coordinate = map?.getView().getCenter();
        if (!coordinate) return;
        const rect = event.currentTarget.getBoundingClientRect();
        props.onContextMenu?.({
          x: rect.left + rect.width / 2,
          y: rect.top + rect.height / 2,
          coordinate: toLonLat(coordinate),
          returnFocus: event.currentTarget,
          featureId: props.selectedId,
        });
      }}
    />
  );
}

export default memo(MapView);
