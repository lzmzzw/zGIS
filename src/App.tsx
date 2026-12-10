import { explainAnalysisResult, analysisLayerNotes, restoreAnalysisSourceIds } from "./analysisResult";
import { t, useLocale } from "./i18n";
import {
  assertDatabaseUnchanged,
  synchronizeDatabaseLayer,
  resolveDatabaseConflicts,
  type DatabaseSynchronization,
} from "./databaseRecovery";
import { layerSource } from "./layerSource";
const GdbPanel = lazy(() => import("./GdbPanel"));
import { isGdbLayer, assertWritableLayer } from "./gdb";
import { sameFeatures } from "./featureEquality";
import {
  applyRecoveryWalEntries,
  createRecoveryWriter,
  diffLayersForRecoveryWal,
  extractRecoveryRevisionFast,
  extractSnapshotMetadataForWal,
  peekRecoveryRevision,
  recoveryJournalText,
  writeRecoveryJournal,
  type WalEntry,
} from "./recoveryWriter";
import type { TextContent } from "./textContent";
import { useAttributeSearch } from "./useAttributeSearch";
import { MAX_FILE_BYTES } from "./fileLimits";
import HeaderMenu from "./HeaderMenu";
import {
  lazy,
  Suspense,
  useCallback,
  useMemo,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isMacOS, primaryModifier } from "./platform";
import {
  FolderOpen,
  Save,
  Download,
  Undo2,
  Redo2,
  Pencil,
  Trash2,
  LocateFixed,
  Database,
  Magnet,
  ChevronDown,
  ChevronUp,
  Plus,
  X,
  Check,
  LoaderCircle,
  Search,
  ChevronLeft,
  ChevronRight,
  Bot,
  Minus,
  Square,
  Copy,
  Maximize2,
  Minimize2,
  LogOut,
} from "lucide-react";
import BasemapControl from "./BasemapControl";
import ContextMenu, {
  type ContextMenuAnchor,
  type ContextMenuItem,
} from "./ContextMenu";
import { cellText, parseCellValue } from "./attributeEditing";
import LayerTree from "./LayerTreePanel";
import brandMarkUrl from "./zgis.svg";
const PostgisManager = lazy(() => import("./PostgisManager"));
import {
  reconcileTree,
  orderedTreeLayers,
  moveTreeNode,
  addTreeGroup,
  dissolveTreeGroup,
  deleteTreeGroup,
  treeGroupLayerIds,
  updateTreeGroup,
  type LayerTreeNode,
} from "./layerTree";
import {
  EDIT_TOOLS as tools,
  ErrorContext,
  IconButton,
  Modal,
  errorText,
  nativeTextTarget,
  normalizeGeoFeatures,
  stringify,
} from "./components/AppPrimitives";
import { useWindowChrome } from "./hooks/useWindowChrome";
import { useBasemapConfig } from "./hooks/useBasemapConfig";
import { useMcpSync } from "./hooks/useMcpSync";
const SettingsPage = lazy(() => import("./SettingsPage"));
import type { SettingsCategory } from "./SettingsPage";
const AgentPanel = lazy(() => import("./AgentPanel"));
import RightSidebar from "./RightSidebar";
const LayerInspector = lazy(() =>
  import("./LayerInspector").then((m) => ({ default: m.LayerInspector })),
);
import type { LayerDisplayPatch } from "./LayerInspector";
const CommandPalette = lazy(() => import("./CommandPalette"));
import { createUiCommands } from "./uiCommands";
import { captureAnalysisLocation, type AnalysisFocus } from "./analysisLocation";
const loadProcessingToolbox = () => import("./ProcessingToolbox");
const ProcessingToolbox = lazy(loadProcessingToolbox);
import type {
  ProcessingRequest,
  ProcessingOutcome,
} from "./ProcessingToolbox";
import { getAnalysisToolMeta } from "./analysisToolMeta";
import MapView, { type Tool, type DrawDraft } from "./MapView";
import { ImportPanel, ExportPanel } from "./FilePanels";
import { LoadPanel } from "./DatabasePanels";
import { reconcileDisplayFieldChange } from "./layerDisplay";
import { databaseChanges } from "./dbChanges";
import {
  restoreWorkspace,
  snapshotWorkspaceContent,
  selectRecoverySnapshot,
  type WorkspaceEditSession,
} from "./workspace";
import {
  exportGeoJSONContent,
  exportCsvContent,
  cloneFeatures,
  validateGeometry,
  geometryToWkt,
  geometryFromWkt,
  makeLayer,
  parseProperties,
} from "./domain/core";
import type { DocumentLayer, GeoFeature, ImportOptions } from "./domain/types";
import { parseInWorker, cancelParsing } from "./workers";
import {
  api,
  desktop,
  download,
  onFilesDropped,
  onL3ConfirmUpdate,
  onMcpUiCommand,
  type DroppedFiles,
  readNativeFiles,
  type InputFile,
  type DbLayer,
  type DbConnection,
  type AnalysisLayer,
} from "./bridge";
import L3ConfirmBar from "./components/L3ConfirmBar";
import {
  applyFeatureAttributeUpdates,
  applyFeatureDeletions,
  buildLayerStylePatch,
  extractLayerDisplayPatch,
  revertFeatureAttributePatch,
  revertFeatureDeletionPatch,
  summarizeLayerForAgent,
  type AgentContextSnapshot,
  type AiTimelineEntry,
  type FeatureAttributeUpdate,
  type McpUiCommand,
  type PendingL3Action,
  type ViewportCommand,
} from "./mcpUiBridge";

type WorkspaceContext =
  | {
      kind: "map";
      anchor: ContextMenuAnchor;
      layerId?: string;
      featureId?: string;
      coordinate: number[];
    }
  | {
      kind: "record";
      anchor: ContextMenuAnchor;
      layerId: string;
      featureId: string;
      field?: string;
    }
  | { kind: "field"; anchor: ContextMenuAnchor; layerId: string; field: string }
  | { kind: "text"; anchor: ContextMenuAnchor; text: string };
interface History {
  past: GeoFeature[][];
  future: GeoFeature[][];
  pastFields?: string[][];
  futureFields?: string[][];
  pastSchemas?: DocumentLayer["schemaChanges"][];
  futureSchemas?: DocumentLayer["schemaChanges"][];
}
export default function App() {
  const { locale } = useLocale();
  const [error, setError] = useState("");
  const { windowMaximized } = useWindowChrome(setError);
  useEffect(() => {
    if (desktop) void api.setLocale(locale).catch((reason) => setError(errorText(reason)));
  }, [locale]);
  const [context, setContext] = useState<WorkspaceContext>();

  const [agentOpen, setAgentOpen] = useState(false);
  const [agentMounted, setAgentMounted] = useState(false);
  const [toolboxOpen, setToolboxOpen] = useState(false);
  const [commandOpen, setCommandOpen] = useState(false);
  const [requestedTool, setRequestedTool] = useState<{ id: string; nonce: number }>();
  const [inspector, setInspector] = useState<{ layerId: string; nonce: number }>();
  const [stylePreview, setStylePreview] = useState<LayerDisplayPatch>();
  const [toolboxMounted, setToolboxMounted] = useState(false);
  const [toolboxRunning, setToolboxRunning] = useState(false);
  const toolboxTrigger = useRef<HTMLButtonElement>(null);
  const [layers, setLayers] = useState<DocumentLayer[]>([]);
  const [activeId, setActiveId] = useState<string>();
  const [selectedId, setSelectedId] = useState<string>();
  const centerImmediately = useRef(true);
  const [tool, setTool] = useState<Tool>("select");
  const [editingLayerId, setEditingLayerId] = useState<string>();
  const [drawDraft, setDrawDraft] = useState<DrawDraft | null>(null);
  const [gestureActive, setGestureActive] = useState(false);
  const [cancelNonce, setCancelNonce] = useState(0);
  const [busyKind, setBusyKind] = useState<"parse" | "analysis" | null>(null);
  const analysisJob = useRef<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [undoNodeNonce, setUndoNodeNonce] = useState(0);
  const restoringSession = useRef<WorkspaceEditSession | undefined>(undefined);
  const restoringPanel = useRef<WorkspaceEditSession["panelDraft"]>(undefined);
  const sessionRef = useRef<WorkspaceEditSession | undefined>(undefined);
  const saveStopsEditing = useRef(false);
  const [newLayerName, setNewLayerName] = useState(() => t("新建图层"));
  const [newGeometryType, setNewGeometryType] = useState<
    "Point" | "LineString" | "Polygon"
  >("Polygon");
  const [newLayerFields, setNewLayerFields] = useState("");
  const editingBaseline = useRef<
    | {
        id: string;
        features: GeoFeature[];
        dirty: boolean;
        fieldNames?: string[];
        schemaChanges?: DocumentLayer["schemaChanges"];
      }
    | undefined
  >(undefined);
  const exportSaveLayerId = useRef<string | undefined>(undefined);
  const editing = Boolean(activeId && editingLayerId === activeId);
  const {
    services,
    configReady,
    configQueue,
    configError,
    basemap,
    setBasemap,
    basemapVisible,
    setBasemapVisible,
    changeServices,
  } = useBasemapConfig(setError);
  const [theme, setTheme] = useState<"dark" | "light">(() => {
    try {
      return localStorage.getItem("zgis.theme") === "light" ? "light" : "dark";
    } catch {
      return "dark";
    }
  });
  const [settingCategory, setSettingCategory] =
    useState<SettingsCategory>("appearance");
  const [snapping, setSnapping] = useState(true);
  const [layersOpen, setLayersOpen] = useState(true);
  const [layerPanelWidth, setLayerPanelWidth] = useState(() => {
    try {
      const saved = Number(localStorage.getItem("zgis.layerPanelWidth"));
      return saved >= 200 && saved <= 480 ? Math.round(saved) : 260;
    } catch {
      return 260;
    }
  });
  const [workspaceWidth, setWorkspaceWidth] = useState(window.innerWidth);
  const workspaceElement = useRef<HTMLElement>(null);
  const rightSidebarOpen = toolboxOpen || Boolean(inspector) || (agentOpen && desktop);
  const [sidebarWidth, setSidebarWidth] = useState(() => {
    try {
      // Prefer the shared preference, then migrate an existing dock width.
      for (const key of [
        "zgis.rightSidebarWidth",
        "zgis.toolboxWidth",
        "zgis.agentWidth",
      ]) {
        const value = Number(localStorage.getItem(key));
        if (value >= 320 && value <= 720) return Math.round(value);
      }
    } catch {
      // Keep the dock usable when preferences are unavailable.
    }
    return 400;
  });
  const layerPanelMaxWidth = Math.max(
    200,
    Math.min(480, workspaceWidth - 360 - (rightSidebarOpen ? 320 : 0)),
  );
  const shownLayerPanelWidth = Math.min(layerPanelWidth, layerPanelMaxWidth);
  const sidebarMaxWidth = Math.max(
    320,
    Math.min(
      720,
      workspaceWidth - (layersOpen ? shownLayerPanelWidth : 0) - 360,
    ),
  );
  const shownSidebarWidth = Math.min(sidebarWidth, sidebarMaxWidth);
  useEffect(() => {
    try {
      localStorage.setItem("zgis.layerPanelWidth", String(layerPanelWidth));
      localStorage.setItem("zgis.rightSidebarWidth", String(sidebarWidth));
    } catch {
      /* 当前窗口仍可调整宽度。 */
    }
  }, [layerPanelWidth, sidebarWidth]);
  useEffect(() => {
    const workspace = workspaceElement.current;
    if (!workspace) return;
    const observer = new ResizeObserver(() => {
      if (workspace.clientWidth) setWorkspaceWidth(workspace.clientWidth);
    });
    observer.observe(workspace);
    return () => observer.disconnect();
  }, []);

  const [tree, setTree] = useState<LayerTreeNode[]>([]);
  const mapLayers = useMemo(
    () =>
      orderedTreeLayers(
        reconcileTree(
          tree,
          layers.map((l) => l.id),
        ),
        layers,
      ),
    [tree, layers],
  );
  const currentTree = useRef(tree);
  currentTree.current = tree;
  const insertionGroup = useRef<string | undefined>(undefined);
  const [mysqlSourceCount, setMysqlSourceCount] = useState(0);
  const [postgisSourceCount, setPostgisSourceCount] = useState(0);
  const [postgisManagerMounted, setPostgisManagerMounted] = useState(false);
  const [mysqlManagerMounted, setMysqlManagerMounted] = useState(false);
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    void api.databaseSources().then((items) => {
      if (!disposed) setPostgisSourceCount(items.length);
    }).catch(() => {});
    void api.mysqlSources().then((items) => {
      if (!disposed) setMysqlSourceCount(items.length);
    }).catch(() => {});
    return () => { disposed = true; };
  }, []);
  useEffect(() => {
    setTree((old) =>
      reconcileTree(
        old,
        layers.map((l) => l.id),
      ),
    );
  }, [layers]);
  const [tableEditing, setTableEditing] = useState(false);
  const [closingLayerId, setClosingLayerId] = useState<string>();
  const [featurePreview, setFeaturePreview] = useState(false);
  const [tableMaximized, setTableMaximized] = useState(false);
  const [columnWidths, setColumnWidths] = useState<
    Record<string, Record<string, number>>
  >({});
  const [columnOrders, setColumnOrders] = useState<Record<string, string[]>>(
    {},
  );
  const columnDrag = useRef<string | null>(null);
  const columnResize = useRef<{ x: number; width: number } | null>(null);
  const [cellDraft, setCellDraft] = useState<{
    layerId: string;
    featureId: string;
    field: string;
    text: string;
    original: unknown;
    isNull: boolean;
    error: string;
  } | null>(null);
  const [tableHeight, setTableHeight] = useState(250);
  const [cellConfirmation, setCellConfirmation] = useState(false);
  const cellDestination = useRef<{ featureId: string; field?: string } | null>(
    null,
  );
  const [featureFitNonce, setFeatureFitNonce] = useState(0);
  const [analysisFocus, setAnalysisFocus] = useState<AnalysisFocus>();
  useEffect(() => {
    if (!toolboxOpen || editingLayerId) setAnalysisFocus(undefined);
  }, [toolboxOpen, editingLayerId]);
  const [finishNonce, setFinishNonce] = useState(0);
  const [nodeCount, setNodeCount] = useState(0);
  const [fitNonce, setFitNonce] = useState(0);
  const [viewportCommand, setViewportCommand] = useState<ViewportCommand>();
  const [pendingL3, setPendingL3] = useState<PendingL3Action[]>([]);
  const [aiTimeline, setAiTimeline] = useState<AiTimelineEntry[]>([]);
  const aiUndoCallbacks = useRef(new Map<string, () => void>());
  const coordsRef = useRef<HTMLDivElement>(null);
  const updatePosition = useCallback((coords: number[]) => {
    if (coordsRef.current && coords.length >= 2) {
      coordsRef.current.textContent = `${coords[0].toFixed(5)}, ${coords[1].toFixed(5)}`;
    }
  }, []);
  const [bounds, setBounds] = useState<number[]>([-180, -85, 180, 85]);
  const [dbUseViewport, setDbUseViewport] = useState(false);
  const dbBounds = useRef(new Map<string, number[]>());
  const [status, setStatus] = useState("就绪");
  const [busy, setBusy] = useState(false);
  const [uncertainDocs, setUncertainDocs] = useState(new Set<string>());
  const [modal, setModal] = useState<
    | "import"
    | "gdb"
    | "export"
    | "db-load"
    | "db-conflicts"
    | "postgis-manager"
    | "mysql-manager"
    | "rename-field"
    | "delete-field"
    | "settings"
    | "close"
    | "exit-edit"
    | "quit"
    | "json"
    | "wkt"
    | "field"
    | "layer"
    | "delete"
    | "new-layer"
    | null
  >(null);
  const [pendingFiles, setPendingFiles] = useState<InputFile[]>([]);
  const [exportMode, setExportMode] = useState("geojson");
  const [exportCrs, setExportCrs] = useState("EPSG:4326");
  const [exportFilename, setExportFilename] = useState("");
  const [search, setSearch] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [page, setPage] = useState(0);
  const [tableLocateNonce, setTableLocateNonce] = useState(0);
  const [tableOpen, setTableOpen] = useState(false);
  const [propertyText, setPropertyText] = useState("{}");
  const [wktText, setWktText] = useState("");
  const [newField, setNewField] = useState("");
  const [fieldTarget, setFieldTarget] = useState("");
  const [recoveryReady, setRecoveryReady] = useState(!desktop);
  const snapshotWriter = useRef(
    createRecoveryWriter<TextContent>((content) => api.backup(content)),
  );
  const exitPending = useRef(false);
  const updateToInstall = useRef<string | null>(null);
  const exitPreviousModal = useRef<typeof modal>(null);
  const busyRef = useRef(false);
  busyRef.current = busy;
  const recoveryBlocked = useRef(false);
  const histories = useRef(new Map<string, History>());
  const [, refreshHistory] = useState(0);
  const [databaseConflicts, setDatabaseConflicts] = useState<
    Record<
      string,
      {
        remote: GeoFeature[];
        records: DatabaseSynchronization["conflictRecords"];
      }
    >
  >({});
  const [conflictChoices, setConflictChoices] = useState<
    Record<string, "local" | "remote">
  >({});
  const connectionSources = useRef(new Map<string, string>());
  const recoveredConnections = useRef(new Map<string, Promise<string>>());
  const recoveryReconnects = useRef(new Set<string>());
  const databaseRuntimeAlive = useRef(true);
  const dbBaselines = useRef(new Map<string, GeoFeature[]>());
  const dbReadLimits = useRef(new Map<string, number>());
  const input = useRef<HTMLInputElement>(null);
  const currentLayers = useRef(layers);
  currentLayers.current = layers;
  const draftModal = modal === "quit" ? exitPreviousModal.current : modal;
  const sessionHistory = editingLayerId
    ? histories.current.get(editingLayerId)
    : undefined;
  sessionRef.current = editingLayerId
    ? {
        layerId: editingLayerId,
        selectedId: layers
          .find((l) => l.id === editingLayerId)
          ?.features.some((f) => f.id === selectedId)
          ? selectedId
          : undefined,
        tool,
        snapping,
        drawDraft: drawDraft ?? undefined,
        cellDraft: cellDraft
          ? {
              featureId: cellDraft.featureId,
              field: cellDraft.field,
              text: cellDraft.text,
              isNull: cellDraft.isNull,
            }
          : undefined,
        panelDraft:
          !featurePreview &&
          (draftModal === "json" || draftModal === "wkt") &&
          selectedId
            ? {
                kind: draftModal,
                featureId: selectedId,
                text: draftModal === "json" ? propertyText : wktText,
              }
            : undefined,
        history:
          sessionHistory || editingBaseline.current
            ? {
                undo: sessionHistory?.past ?? [],
                redo: sessionHistory?.future ?? [],
                undoFieldNames: sessionHistory?.pastFields,
                redoFieldNames: sessionHistory?.futureFields,
                baseline: editingBaseline.current
                  ? {
                      features: editingBaseline.current.features,
                      dirty: editingBaseline.current.dirty,
                      fieldNames: editingBaseline.current.fieldNames,
                    }
                  : undefined,
              }
            : undefined,
      }
    : undefined;
  const active = useMemo(
    () => layers.find((layer) => layer.id === activeId),
    [layers, activeId],
  );
  const activeIdRef = useRef(activeId);
  activeIdRef.current = activeId;
  const selectedIdRef = useRef(selectedId);
  selectedIdRef.current = selectedId;
  const analysisFocusRef = useRef(analysisFocus);
  analysisFocusRef.current = analysisFocus;
  const basemapRef = useRef(basemap);
  basemapRef.current = basemap;
  const basemapVisibleRef = useRef(basemapVisible);
  basemapVisibleRef.current = basemapVisible;
  const servicesRef = useRef(services);
  servicesRef.current = services;
  const boundsRef = useRef(bounds);
  boundsRef.current = bounds;
  const inspectorRef = useRef(inspector);
  inspectorRef.current = inspector;
  const editingLayerIdRef = useRef(editingLayerId);
  editingLayerIdRef.current = editingLayerId;

  const recordAiTimeline = useCallback(
    (cmd: McpUiCommand, undo?: () => void) => {
      const entryId = cmd.requestId || crypto.randomUUID();
      if (undo) {
        aiUndoCallbacks.current.set(entryId, undo);
      }
      const entry: AiTimelineEntry = {
        id: entryId,
        requestId: cmd.requestId,
        tool: cmd.tool,
        level: cmd.level,
        summary: cmd.summary || cmd.tool,
        timestampMs: Date.now(),
        undoable: Boolean(undo),
        undone: false,
      };
      setAiTimeline((prev) => {
        const next = [entry, ...prev];
        if (next.length > 50) {
          for (const dropped of next.slice(50)) {
            aiUndoCallbacks.current.delete(dropped.id);
          }
          return next.slice(0, 50);
        }
        return next;
      });
    },
    [],
  );

  const handleUndoAiEntry = useCallback((entryId: string) => {
    const rollback = aiUndoCallbacks.current.get(entryId);
    if (!rollback) return;
    aiUndoCallbacks.current.delete(entryId);
    try {
      rollback();
      setAiTimeline((prev) =>
        prev.map((item) =>
          item.id === entryId ? { ...item, undone: true } : item,
        ),
      );
      setStatus("已撤销 AI 操作");
    } catch (reason) {
      setError(errorText(reason));
    }
  }, []);

  const handleClearAiTimeline = useCallback(() => {
    aiUndoCallbacks.current.clear();
    setAiTimeline([]);
  }, []);

  const handleL3Decide = useCallback(
    async (requestId: string, approve: boolean) => {
      try {
        await api.l3ConfirmDecide(requestId, approve);
        setPendingL3((prev) =>
          prev.filter((item) => item.requestId !== requestId),
        );
        setStatus(approve ? "已允许本次磁盘写入" : "已拒绝本次磁盘写入");
      } catch (reason) {
        setError(errorText(reason));
      }
    },
    [],
  );

  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void api
      .l3PendingList()
      .then((list) => {
        if (!disposed && Array.isArray(list)) setPendingL3(list);
      })
      .catch(() => {});
    void onL3ConfirmUpdate((list) => {
      if (!disposed && Array.isArray(list)) setPendingL3(list);
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else cleanup = unlisten;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, []);

  const pushLayerHistory = (layer: DocumentLayer) => {
    const h = histories.current.get(layer.id) ?? { past: [], future: [] };
    h.pastFields ??= h.past.map(() => layer.fieldNames ?? []);
    h.pastSchemas ??= h.past.map(() => layer.schemaChanges ?? []);
    h.past.push(layer.features);
    h.pastFields.push(layer.fieldNames ?? []);
    h.pastSchemas.push(layer.schemaChanges ?? []);
    if (h.past.length > 30) {
      h.past.shift();
      h.pastFields.shift();
      h.pastSchemas.shift();
    }
    h.future = [];
    h.futureFields = [];
    h.futureSchemas = [];
    histories.current.set(layer.id, h);
    refreshHistory((n) => n + 1);
  };

  const mcpUiCommandHandler = useRef<(cmd: McpUiCommand) => void>(() => {});
  mcpUiCommandHandler.current = (cmd) => {
    const finish = (ok: boolean, result?: unknown, err?: string) => {
      void api.mcpUiAck(cmd.requestId, ok, result, err).catch(() => {});
    };
    try {
      const payload = cmd.payload ?? {};
      const findLayer = (rawLayerId: unknown): DocumentLayer => {
        if (typeof rawLayerId !== "string" || !rawLayerId.trim()) {
          throw new Error("缺少有效的 layerId 参数");
        }
        const found = currentLayers.current.find((l) => l.id === rawLayerId);
        if (!found) throw new Error("未找到指定图层");
        return found;
      };

      switch (cmd.tool) {
        case "set_layer_visibility": {
          const layer = findLayer(payload.layerId);
          if (typeof payload.visible !== "boolean") {
            throw new Error("visible 必须为布尔值");
          }
          const visible = payload.visible;
          const previousVisible = layer.visible;
          const next = currentLayers.current.map((l) =>
            l.id === layer.id ? { ...l, visible } : l,
          );
          currentLayers.current = next;
          setLayers(next);
          recordAiTimeline(cmd, () => {
            setLayers((old) => {
              const restored = old.map((l) =>
                l.id === layer.id ? { ...l, visible: previousVisible } : l,
              );
              currentLayers.current = restored;
              return restored;
            });
          });
          setStatus(visible ? "已显示图层" : "已隐藏图层");
          finish(true, { layerId: layer.id, visible, previousVisible });
          return;
        }

        case "set_layer_style": {
          const layer = findLayer(payload.layerId);
          const previousPatch = extractLayerDisplayPatch(layer);
          const nextPatch = buildLayerStylePatch(layer, payload);
          const next = currentLayers.current.map((l) =>
            l.id === layer.id ? { ...l, ...nextPatch } : l,
          );
          currentLayers.current = next;
          setLayers(next);
          if (inspectorRef.current?.layerId === layer.id) {
            setStylePreview(undefined);
            setInspector((old) =>
              old && old.layerId === layer.id
                ? { ...old, nonce: old.nonce + 1 }
                : old,
            );
          }
          recordAiTimeline(cmd, () => {
            setLayers((old) => {
              const restored = old.map((l) =>
                l.id === layer.id ? { ...l, ...previousPatch } : l,
              );
              currentLayers.current = restored;
              return restored;
            });
            if (inspectorRef.current?.layerId === layer.id) {
              setStylePreview(undefined);
              setInspector((old) =>
                old && old.layerId === layer.id
                  ? { ...old, nonce: old.nonce + 1 }
                  : old,
              );
            }
          });
          setStatus("图层样式已更新");
          finish(true, { layerId: layer.id, applied: true });
          return;
        }

        case "zoom_to_layer": {
          let layerId: string | undefined;
          if (payload.layerId !== undefined && payload.layerId !== null) {
            layerId = findLayer(payload.layerId).id;
          }
          let bbox: [number, number, number, number] | undefined;
          if (payload.bbox !== undefined && payload.bbox !== null) {
            if (
              !Array.isArray(payload.bbox) ||
              payload.bbox.length !== 4 ||
              payload.bbox.some(
                (v) => typeof v !== "number" || !Number.isFinite(v),
              )
            ) {
              throw new Error("bbox 必须为 4 个有限经纬度数值");
            }
            const [w, s, e, n] = payload.bbox as [
              number,
              number,
              number,
              number,
            ];
            if (w > e || s > n) {
              throw new Error("bbox 最小坐标不能大于最大坐标");
            }
            bbox = [w, s, e, n];
          }
          let featureIds: string[] | undefined;
          if (payload.featureIds !== undefined && payload.featureIds !== null) {
            if (
              !Array.isArray(payload.featureIds) ||
              payload.featureIds.some((id) => typeof id !== "string" || !id)
            ) {
              throw new Error("featureIds 必须为非空字符串数组");
            }
            featureIds = payload.featureIds as string[];
          }
          const prevBounds =
            boundsRef.current.length === 4 &&
            boundsRef.current.every(Number.isFinite)
              ? ([...boundsRef.current] as [number, number, number, number])
              : undefined;
          setViewportCommand((old) => ({
            nonce: (old?.nonce ?? 0) + 1,
            layerId,
            bbox,
            featureIds,
          }));
          recordAiTimeline(
            cmd,
            prevBounds
              ? () => {
                  setViewportCommand((old) => ({
                    nonce: (old?.nonce ?? 0) + 1,
                    bbox: prevBounds,
                  }));
                }
              : undefined,
          );
          finish(true, {
            zoomed: true,
            layerId: layerId ?? null,
            bbox: bbox ?? null,
            featureCount: featureIds?.length ?? null,
          });
          return;
        }

        case "select_features": {
          const layer = findLayer(payload.layerId);
          if (
            editingLayerIdRef.current &&
            editingLayerIdRef.current !== layer.id
          ) {
            throw new Error("当前正在编辑其他图层，请先退出编辑再切换图层");
          }
          if (
            !Array.isArray(payload.featureIds) ||
            payload.featureIds.length > 5000 ||
            payload.featureIds.some((id) => typeof id !== "string" || !id)
          ) {
            throw new Error("featureIds 必须为不超过 5000 项的字符串数组");
          }
          const requested = payload.featureIds as string[];
          const existing = new Set(layer.features.map((f) => f.id));
          const matched: string[] = [];
          const missingIds: string[] = [];
          const seen = new Set<string>();
          for (const id of requested) {
            if (seen.has(id)) continue;
            seen.add(id);
            if (existing.has(id)) matched.push(id);
            else missingIds.push(id);
          }
          const fit = Boolean(payload.fit);
          const prevActiveId = activeIdRef.current;
          const prevSelectedId = selectedIdRef.current;
          const prevFocus = analysisFocusRef.current;
          setActiveId(layer.id);
          setSelectedId(matched[0]);
          setAnalysisFocus(
            matched.length > 0
              ? { layerId: layer.id, featureIds: matched, fit }
              : undefined,
          );
          recordAiTimeline(cmd, () => {
            setActiveId(prevActiveId);
            setSelectedId(prevSelectedId);
            setAnalysisFocus(prevFocus);
          });
          finish(true, {
            layerId: layer.id,
            selectedCount: matched.length,
            missingIds,
          });
          return;
        }

        case "set_basemap": {
          const hasBasemapId =
            payload.basemapId !== undefined && payload.basemapId !== null;
          const hasVisible =
            payload.visible !== undefined && payload.visible !== null;
          if (!hasBasemapId && !hasVisible) {
            throw new Error("请提供 basemapId 或 visible 参数");
          }
          let nextBasemapId = basemapRef.current;
          if (hasBasemapId) {
            if (typeof payload.basemapId !== "string" || !payload.basemapId.trim()) {
              throw new Error("basemapId 必须为非空字符串");
            }
            const targetId = payload.basemapId.trim();
            if (targetId !== "none") {
              const service = servicesRef.current.find(
                (s) => s.id === targetId && s.enabled !== false,
              );
              if (!service) {
                throw new Error("未找到指定的可用底图服务");
              }
            }
            nextBasemapId = targetId;
          }
          if (hasVisible && typeof payload.visible !== "boolean") {
            throw new Error("visible 必须为布尔值");
          }
          const prevBasemap = basemapRef.current;
          const prevVisible = basemapVisibleRef.current;
          const nextVisible = hasVisible
            ? (payload.visible as boolean)
            : nextBasemapId === "none"
              ? false
              : prevVisible;
          if (hasBasemapId) setBasemap(nextBasemapId);
          if (hasVisible || nextBasemapId === "none")
            setBasemapVisible(nextVisible);
          recordAiTimeline(cmd, () => {
            setBasemap(prevBasemap);
            setBasemapVisible(prevVisible);
          });
          finish(true, { basemapId: nextBasemapId, visible: nextVisible });
          return;
        }

        case "rename_layer": {
          const layer = findLayer(payload.layerId);
          if (typeof payload.displayName !== "string") {
            throw new Error("displayName 必须为字符串");
          }
          const trimmed = payload.displayName.trim();
          if (!trimmed || trimmed.length > 120) {
            throw new Error("图层显示名称须为 1 至 120 个字符");
          }
          const prevDisplayName = layer.displayName;
          const nextDisplayName = trimmed === layer.name ? undefined : trimmed;
          const next = currentLayers.current.map((l) =>
            l.id === layer.id ? { ...l, displayName: nextDisplayName } : l,
          );
          currentLayers.current = next;
          setLayers(next);
          recordAiTimeline(cmd, () => {
            setLayers((old) => {
              const restored = old.map((l) =>
                l.id === layer.id
                  ? { ...l, displayName: prevDisplayName }
                  : l,
              );
              currentLayers.current = restored;
              return restored;
            });
          });
          setStatus("图层别名已设置");
          finish(true, { layerId: layer.id, displayName: trimmed });
          return;
        }

        case "update_feature_attributes": {
          const layer = findLayer(payload.layerId);
          if (isGdbLayer(layer)) {
            throw new Error("GDB 图层只读，不能直接修改属性");
          }
          const res = applyFeatureAttributeUpdates(
            layer,
            payload.updates as FeatureAttributeUpdate[],
          );
          const prevDirty = layer.dirty;
          const postOpFeatures = res.features;
          const patchRecords = res.patchRecords;
          const addedFields = res.addedFields;
          pushLayerHistory(layer);
          const next = currentLayers.current.map((l) =>
            l.id === layer.id
              ? {
                  ...l,
                  features: res.features,
                  fieldNames: res.fieldNames,
                  dirty: true,
                }
              : l,
          );
          currentLayers.current = next;
          setLayers(next);
          recordAiTimeline(cmd, () => {
            const currentLayer = currentLayers.current.find(
              (l) => l.id === layer.id,
            );
            if (!currentLayer) return;
            pushLayerHistory(currentLayer);
            setLayers((old) => {
              const restored = old.map((l) => {
                if (l.id !== layer.id) return l;
                const reverted = revertFeatureAttributePatch(
                  l.features,
                  l.fieldNames,
                  patchRecords,
                  addedFields,
                );
                const diverged =
                  l.features !== postOpFeatures || !l.dirty;
                return {
                  ...l,
                  features: reverted.features,
                  fieldNames: reverted.fieldNames,
                  dirty: diverged ? true : prevDirty,
                };
              });
              currentLayers.current = restored;
              return restored;
            });
          });
          setStatus("属性已更新");
          finish(true, {
            layerId: layer.id,
            updatedCount: res.updatedCount,
            missingIds: res.missingIds,
          });
          return;
        }

        case "delete_features": {
          const layer = findLayer(payload.layerId);
          if (isGdbLayer(layer)) {
            throw new Error("GDB 图层只读，不能直接删除要素");
          }
          const res = applyFeatureDeletions(
            layer,
            payload.featureIds as string[],
          );
          const prevDirty = layer.dirty;
          const postOpFeatures = res.features;
          const deletedFeatures = res.deletedFeatures;
          const prevSelectedId = selectedIdRef.current;
          pushLayerHistory(layer);
          const next = currentLayers.current.map((l) =>
            l.id === layer.id
              ? { ...l, features: res.features, dirty: true }
              : l,
          );
          currentLayers.current = next;
          setLayers(next);
          if (
            activeIdRef.current === layer.id &&
            selectedIdRef.current &&
            !res.features.some((f) => f.id === selectedIdRef.current)
          ) {
            setSelectedId(undefined);
          }
          recordAiTimeline(cmd, () => {
            const currentLayer = currentLayers.current.find(
              (l) => l.id === layer.id,
            );
            if (!currentLayer) return;
            pushLayerHistory(currentLayer);
            let restoredFeatures: GeoFeature[] | undefined;
            setLayers((old) => {
              const restored = old.map((l) => {
                if (l.id !== layer.id) return l;
                const features = revertFeatureDeletionPatch(
                  l.features,
                  deletedFeatures,
                );
                restoredFeatures = features;
                const diverged =
                  l.features !== postOpFeatures || !l.dirty;
                return {
                  ...l,
                  features,
                  dirty: diverged ? true : prevDirty,
                };
              });
              currentLayers.current = restored;
              return restored;
            });
            if (
              activeIdRef.current === layer.id &&
              prevSelectedId &&
              (!restoredFeatures ||
                restoredFeatures.some((f) => f.id === prevSelectedId))
            ) {
              setSelectedId((curr) => curr ?? prevSelectedId);
            }
          });
          setStatus("已删除要素，可撤销或保存编辑");
          finish(true, {
            layerId: layer.id,
            deletedCount: res.deletedCount,
            remainingCount: res.features.length,
            missingIds: res.missingIds,
          });
          return;
        }

        case "split_layer_to_memory": {
          const rawLayers = payload.layers;
          if (!Array.isArray(rawLayers) || rawLayers.length === 0) {
            throw new Error("拆分结果图层列表为空");
          }
          const added: DocumentLayer[] = rawLayers.map((raw, index) => {
            if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
              throw new Error("拆分图层数据格式无效");
            }
            const item = raw as {
              name?: unknown;
              features?: unknown;
            };
            const name =
              typeof item.name === "string" && item.name.trim()
                ? item.name.trim()
                : `split_${index + 1}.geojson`;
            const featureList = Array.isArray(item.features)
              ? item.features
              : [];
            const geoFeatures = normalizeGeoFeatures(featureList);
            return makeLayer(name, geoFeatures, "geojson", {
              dirty: true,
              warnings: ["按属性拆分的内存副本，核对后可保存或导出。"],
            });
          });
          const prevActiveId = activeIdRef.current;
          const addedIds = added.map((l) => l.id);
          const next = [...currentLayers.current, ...added];
          currentLayers.current = next;
          setLayers(next);
          setActiveId(added[0].id);
          setLayersOpen(true);
          setViewportCommand((old) => ({
            nonce: (old?.nonce ?? 0) + 1,
            layerId: added[0].id,
          }));
          recordAiTimeline(cmd, () => {
            const idSet = new Set(addedIds);
            setLayers((old) => {
              const remaining = old.filter((l) => !idSet.has(l.id));
              currentLayers.current = remaining;
              setActiveId((curr) => {
                if (!curr || !idSet.has(curr)) return curr;
                if (
                  prevActiveId &&
                  remaining.some((l) => l.id === prevActiveId)
                ) {
                  return prevActiveId;
                }
                return remaining[0]?.id;
              });
              return remaining;
            });
          });
          setStatus(`已拆分为 ${added.length} 个内存图层`);
          finish(true, {
            layerIds: addedIds,
            layerCount: added.length,
            layers: added.map((l) => ({
              id: l.id,
              name: l.name,
              featureCount: l.features.length,
            })),
          });
          return;
        }

        default: {
          throw new Error("不支持的界面控制指令");
        }
      }
    } catch (reason) {
      finish(false, undefined, errorText(reason));
    }
  };

  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void onMcpUiCommand((cmd) => {
      if (!disposed) mcpUiCommandHandler.current(cmd);
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else cleanup = unlisten;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, []);

  const agentContextSnapshot = useMemo<AgentContextSnapshot>(() => {
    const layerSummaries = layers.map(summarizeLayerForAgent);
    const activeSummary = activeId
      ? layerSummaries.find((item) => item.id === activeId)
      : undefined;
    const selectedFeatureIds =
      analysisFocus &&
      analysisFocus.layerId === activeId &&
      analysisFocus.featureIds.length > 0
        ? analysisFocus.featureIds
        : selectedId
          ? [selectedId]
          : [];
    const viewportBbox =
      bounds.length === 4 && bounds.every(Number.isFinite)
        ? ([bounds[0], bounds[1], bounds[2], bounds[3]] as [
            number,
            number,
            number,
            number,
          ])
        : undefined;
    return {
      activeLayer: activeSummary,
      selectedFeatureIds,
      viewportBbox,
      layers: layerSummaries,
    };
  }, [layers, activeId, selectedId, analysisFocus, bounds]);
  const { waitForSync: waitForMcpSync, isSynced: isMcpSynced } = useMcpSync(
    layers,
    activeId,
    recoveryReady,
    setError,
  );
  const pendingAnalysis = useRef<AnalysisLayer[]>([]);
  const analysisInFlight = useRef<Promise<void> | null>(null);
  const dismissedPublications = useRef(new Set<string>());
  const dismissPublicationLayers = useCallback((layerIds: Iterable<string>) => {
    const pubIds: string[] = [];
    for (const id of layerIds) {
      if (id.startsWith("mcp-publication-")) {
        const pubId = id.slice("mcp-publication-".length);
        if (pubId) {
          dismissedPublications.current.add(pubId);
          pubIds.push(pubId);
        }
      }
    }
    if (pubIds.length > 0 && desktop) {
      void api.mcpResultsAck(pubIds).catch(() => {});
    }
  }, []);
  async function importPendingAnalysis(forExit = false) {
    if (
      !recoveryReady ||
      recoveryBlocked.current ||
      !pendingAnalysis.current.length ||
      (!forExit && (cellDraft || modal || editingLayerId || stylePreview))
    )
      return;
    const publications = [
      ...new Map(
        pendingAnalysis.current.map((result) => [result.id, result]),
      ).values(),
    ];
    const existing = new Set(currentLayers.current.map((layer) => layer.id));
    const added = publications
      .filter(
        (result) =>
          !dismissedPublications.current.has(result.id) &&
          !existing.has(`mcp-publication-${result.id}`),
      )
      .map((result) =>
        makeLayer(
          result.name,
          normalizeGeoFeatures(result.features),
          "geojson",
          {
            id: `mcp-publication-${result.id}`,
            dirty: true,
            warnings: ["空间分析结果副本，核对后可保存或导出。"],
          },
        ),
      );
    if (added.length > 0) {
      const next = [...currentLayers.current, ...added];
      currentLayers.current = next;
      setLayers(next);
      // A publication remains in Rust until its stable layer ID is durable.
      await writeSnapshot(next);
    }
    await api.mcpResultsAck(publications.map((result) => result.id));
    const acknowledged = new Set(publications.map((result) => result.id));
    pendingAnalysis.current = pendingAnalysis.current.filter(
      (result) => !acknowledged.has(result.id),
    );
    const survivingAdded = added.filter(
      (layer) =>
        !dismissedPublications.current.has(
          layer.id.slice("mcp-publication-".length),
        ) && currentLayers.current.some((l) => l.id === layer.id),
    );
    if (!forExit && survivingAdded.length) {
      setActiveId(survivingAdded.at(-1)?.id);
      setLayersOpen(true);
      setFitNonce((n) => n + 1);
    }
    if (survivingAdded.length) {
      setStatus(`已添加 ${survivingAdded.length} 个空间分析结果图层`);
    }
  }
  const importAnalysisRef = useRef(importPendingAnalysis);
  importAnalysisRef.current = importPendingAnalysis;
  useEffect(() => {
    if (!desktop) return;
    let alive = true;
    const poll = () => {
      if (
        document.hidden ||
        analysisInFlight.current ||
        busyRef.current ||
        exitPending.current
      )
        return;
      analysisInFlight.current = (async () => {
        try {
          const incoming = await api.mcpResults();
          if (incoming?.length)
            pendingAnalysis.current = [
              ...new Map(
                [...pendingAnalysis.current, ...incoming].map((result) => [
                  result.id,
                  result,
                ]),
              ).values(),
            ];
          // Save/close may begin while IPC is pending; keep drained data until safe.
          if (alive && !busyRef.current && !exitPending.current)
            await importAnalysisRef.current();
        } catch (reason) {
          if (alive) setError(`空间分析结果读取失败：${errorText(reason)}`);
        } finally {
          analysisInFlight.current = null;
        }
      })();
    };
    const timer = window.setInterval(poll, 1000);
    const onVisibility = () => {
      if (!document.hidden) poll();
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      alive = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);
  const selected = useMemo(
    () => active?.features.find((feature) => feature.id === selectedId),
    [active?.features, selectedId],
  );
  const [, setConnection] = useState<DbConnection>({
    host: "localhost",
    port: 5432,
    database: "",
    user: "",
    password: "",
    sslMode: "require",
  });
  const [connectionId, setConnectionId] = useState("");
  const [dbLayers, setDbLayers] = useState<DbLayer[]>([]);
  const [dbIndex, setDbIndex] = useState(0);
  const [dbWktColumn, setDbWktColumn] = useState("");
  const [dbSrid, setDbSrid] = useState(4326);
  const [dbLimit, setDbLimit] = useState(10000);
  const [dbEngine, setDbEngine] = useState<"postgis" | "mysql">("postgis");
  const [targetSchema, setTargetSchema] = useState("public");
  const [targetTable, setTargetTable] = useState("");
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    try {
      localStorage.setItem("zgis.theme", theme);
    } catch {
      /* Theme remains usable when storage is unavailable. */
    }
  }, [theme]);
  function openModal(value: typeof modal) {
    setContext(undefined);
    if (isGdbLayer(active) && value && ["field", "rename-field", "delete-field", "delete"].includes(value)) {
      setError("GDB 图层只读，请使用导出生成新文件");
      return;
    }
    if (drawDraft && value && !["settings", "quit"].includes(value)) {
      setError("请先完成或取消当前绘制");
      return;
    }
    if (cellDraft && value && !["settings", "quit"].includes(value)) {
      setError("请先应用或取消当前单元格编辑");
      return;
    }
    if (value === "export" && active)
      setExportFilename(
        (active.displayName ?? active.name).replace(/\.[^.]+$/, "") +
          (exportMode === "shp"
            ? ".zip"
            : exportMode === "geojson"
              ? ".geojson"
              : ".csv"),
      );
    setError("");
    setFeaturePreview(false);
    setModal(value);
  }
  useEffect(() => {
    if (modal !== "export" && modal !== "quit")
      exportSaveLayerId.current = undefined;
  }, [modal]);
  function selectFeature(id?: string, locateInTable = false) {
    if (cellDraft && id !== cellDraft.featureId) {
      if (!leaveCell(id ? { featureId: id } : undefined)) return;
    }
    centerImmediately.current = locateInTable;
    setSelectedId(id);
    if (id && locateInTable) {
      setSearch("");
      // Map/record navigation must locate against the unfiltered data in the
      // same render, rather than wait for the text-input debounce to expire.
      setSearchQuery("");
      setTableOpen(true);
      setTableLocateNonce((n) => n + 1);
    }
  }
  function openFiles() {
    insertionGroup.current = undefined;
    requestFiles();
  }
  function openGdb() {
    if (!desktop || busyRef.current) return;
    if (editingLayerId || cellDraft) {
      setError("请先保存并退出当前图层编辑，再打开文件");
      return;
    }
    insertionGroup.current = undefined;
    openModal("gdb");
  }
  function requestFiles() {
    if (editingLayerId) {
      setError("请先保存并退出当前图层编辑，再打开文件");
      return;
    }
    if (cellDraft) {
      setError("请先应用或取消当前单元格编辑");
      return;
    }
    if (desktop) void openDesktopFiles();
    else input.current?.click();
  }
  async function openDesktopFiles() {
    if (busyRef.current) return;
    let files: InputFile[] = [];
    await task(async () => {
      files = await api.open();
    });
    if (files.length) await acceptFiles(files);
  }
  const droppedHandler = useRef<(payload: DroppedFiles) => void>(() => {});
  droppedHandler.current = (payload) => {
    if (payload.error) {
      setError(payload.error);
      setStatus("拖入失败");
      return;
    }
    if (
      busyRef.current ||
      modal ||
      !recoveryReady ||
      !configReady ||
      Boolean(editingLayerId) ||
      exitPending.current
    ) {
      setError("当前操作尚未完成，请关闭面板或等待后重新拖入文件");
      return;
    }
    insertionGroup.current = undefined;
    void (async () => {
      let files: InputFile[] = [];
      await task(async () => { files = await readNativeFiles(payload.files); });
      if (files.length) await importSelected(files);
    })();
  };
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void onFilesDropped((payload) => {
      if (!disposed) droppedHandler.current(payload);
    })
      .then((unlisten) => {
        if (disposed) unlisten();
        else cleanup = unlisten;
      })
      .catch((reason) => {
        if (!disposed) setError(`文件拖入监听失败：${errorText(reason)}`);
      });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, []);
  function openSources() {
    setLayersOpen(true);
    insertionGroup.current = undefined;
    requestSources();
  }
  function requestSources(engine: "postgis" | "mysql" = "postgis") {
    if (editingLayerId || cellDraft) {
      setError("请先保存并退出当前图层编辑，再加载数据源");
      return;
    }
    if (engine === "mysql") setMysqlManagerMounted(true);
    else setPostgisManagerMounted(true);
    openModal(engine === "mysql" ? "mysql-manager" : "postgis-manager");
  }
  function writeSnapshot(documents: DocumentLayer[], omitEditSession = false) {
    clearTimeout(recoveryTimer.current);
    recoveryTimer.current = undefined;
    if (
      !omitEditSession &&
      sessionRef.current?.selectedId &&
      !documents
        .find((l) => l.id === sessionRef.current?.layerId)
        ?.features.some((f) => f.id === sessionRef.current?.selectedId)
    ) {
      sessionRef.current = { ...sessionRef.current, selectedId: undefined };
      setSelectedId(undefined);
    }
    const content = snapshotWorkspaceContent(
      documents,
      currentTree.current,
      omitEditSession ? undefined : sessionRef.current,
    );
    const rev = peekRecoveryRevision(content);
    recoverySnapshotRev.current = rev ?? recoverySnapshotRev.current + 1;
    walBaseline.current = omitEditSession
      ? null
      : {
          layers: documents,
          tree: currentTree.current,
          editingLayerId: editingLayerIdRef.current,
          editingSnapping: editingSnappingRef.current,
          drawDraft: drawDraftRef.current,
          cellDraft: cellDraftRef.current,
          panelDraftKind: panelDraftKindRef.current,
          panelDraftFeatureId: panelDraftFeatureIdRef.current,
          panelDraftText: panelDraftTextRef.current,
        };
    const seqAtCapture = walSeq.current;
    // 小快照日志覆盖原生写入前的强退窗口；大快照只走原生二进制备份。
    writeRecoveryJournal(content, undefined, documents);
    return persistSnapshot(content, true, seqAtCapture);
  }
  function persistSnapshot(
    content: TextContent,
    barrier = false,
    seqAtCapture?: number,
  ) {
    return snapshotWriter.current(content, barrier).then((persisted) => {
      try {
        if (localStorage.getItem("zgis.editRecovery") === recoveryJournalText(persisted))
          localStorage.removeItem("zgis.editRecovery");
      } catch {
        /* Native snapshot is durable. */
      }
      if (
        seqAtCapture !== undefined &&
        walSeq.current !== seqAtCapture &&
        !exitPending.current
      ) {
        if (busyRef.current) recoveryPending.current = true;
        else scheduleRecoverySnapshot(150);
      }
    });
  }
  async function requestExit(updateVersion?: string) {
    if (
      busyRef.current ||
      !recoveryReady ||
      !configReady ||
      exitPending.current
    )
      return;
    exitPending.current = true;
    updateToInstall.current = updateVersion ?? null;
    try {
      await analysisInFlight.current;
      const incoming = await api.mcpResults();
      if (incoming?.length)
        pendingAnalysis.current = [
          ...new Map(
            [...pendingAnalysis.current, ...incoming].map((result) => [
              result.id,
              result,
            ]),
          ).values(),
        ];
      await importAnalysisRef.current();
    } catch (reason) {
      exitPending.current = false;
      setError(errorText(reason));
      return;
    }
    setError("");
    if (
      Boolean(editingLayerId) ||
      cellDraft !== null ||
      Boolean(stylePreview) ||
      (editable &&
        !featurePreview &&
        (modal === "json" || modal === "wkt" || modal === "field"))
    ) {
      exitPreviousModal.current = modal;
      setModal("quit");
    } else await processExit();
  }
  function cancelExit() {
    if (busyRef.current) return;
    exitPending.current = false;
    updateToInstall.current = null;
    openModal(exitPreviousModal.current);
  }
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    api
      .recover()
      .then(async (raw) => {
        if (disposed) return;
        raw = selectRecoverySnapshot(raw, null);
        try {
          raw = selectRecoverySnapshot(
            raw,
            localStorage.getItem("zgis.editRecovery"),
          );
        } catch {
          /* Native recovery remains available. */
        }
        if (raw) {
          const restored = restoreWorkspace(raw);
          let restoredLayers = restored.layers;
          let restoredSession = restored.session;
          let walEntries: WalEntry[] = [];
          try {
            walEntries = await api.recoveryWalRead();
          } catch {
            /* WAL unavailable; preserve base recovery snapshot. */
          }
          if (disposed) return;
          let snapshotRev = extractRecoveryRevisionFast(raw);
          let replayedWal = false;
          if (walEntries.length > 0 && restoredLayers.length > 0) {
            const meta = extractSnapshotMetadataForWal(raw, restoredLayers);
            snapshotRev = meta.snapshotRevision;
            const nextLayers = applyRecoveryWalEntries(
              restoredLayers,
              walEntries,
              snapshotRev,
              meta.layerIdRemap,
            );
            if (nextLayers !== restoredLayers) {
              restoredLayers = nextLayers;
              replayedWal = true;
              if (restoredSession) {
                const sessionLayer = restoredLayers.find(
                  (item) => item.id === restoredSession!.layerId,
                );
                if (!sessionLayer) {
                  restoredSession = undefined;
                } else {
                  const hasFeature = (id?: string) =>
                    Boolean(id && sessionLayer.features.some((f) => f.id === id));
                  restoredSession = {
                    ...restoredSession,
                    selectedId: hasFeature(restoredSession.selectedId)
                      ? restoredSession.selectedId
                      : undefined,
                    cellDraft:
                      restoredSession.cellDraft &&
                      hasFeature(restoredSession.cellDraft.featureId)
                        ? restoredSession.cellDraft
                        : undefined,
                    panelDraft:
                      restoredSession.panelDraft &&
                      hasFeature(restoredSession.panelDraft.featureId)
                        ? restoredSession.panelDraft
                        : undefined,
                  };
                }
              }
            }
          }
          recoverySnapshotRev.current = snapshotRev;
          if (!replayedWal && !restoredSession) {
            walBaseline.current = {
              layers: restoredLayers,
              tree: restored.tree,
              editingLayerId: undefined,
              editingSnapping: false,
              drawDraft: null,
              cellDraft: null,
              panelDraftKind: null,
              panelDraftFeatureId: undefined,
              panelDraftText: undefined,
            };
          }
          setTree(restored.tree);
          if (restoredLayers.length) {
            addLayers(restoredLayers);
            restoringSession.current = restoredSession;
            if (restoredSession) setActiveId(restoredSession.layerId);
            setStatus(`已恢复 ${restoredLayers.length} 个本地副本`);
          }
        }
      })
      .catch((reason) => {
        if (disposed) return;
        recoveryBlocked.current = true;
        setError("恢复副本加载失败：" + errorText(reason));
      })
      .finally(() => {
        if (!disposed) setRecoveryReady(true);
      });
    return () => {
      disposed = true;
    };
  }, []);
  useEffect(() => {
    databaseRuntimeAlive.current = true;
    return () => {
      databaseRuntimeAlive.current = false;
      for (const [key, pending] of recoveredConnections.current) {
        void pending
          .then((id) =>
            key.startsWith("mysql/")
              ? api.disconnectMysql(id)
              : api.disconnect(id),
          )
          .catch(() => {});
      }
    };
  }, []);
  useEffect(() => {
    if (!desktop || !recoveryReady) return;
    for (const layer of layers) {
      if (
        !layer.db ||
        layer.db.connectionId ||
        recoveryReconnects.current.has(layer.id)
      )
        continue;
      recoveryReconnects.current.add(layer.id);
      void reconnectDatabaseLayer(layer).catch(() => {});
    }
  }, [recoveryReady, layers]);
  const exitHandler = useRef(requestExit);
  exitHandler.current = requestExit;
  useEffect(() => {
    if (!desktop) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    getCurrentWindow()
      .onCloseRequested((event) => {
        event.preventDefault();
        exitHandler.current();
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      })
      .catch((reason) => setError(errorText(reason)));
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);
  const recoveryPending = useRef(false);
  const recoveryTimer = useRef<ReturnType<typeof setTimeout> | undefined>(
    undefined,
  );
  const recoverySnapshotRev = useRef(0);
  const walSeq = useRef(0);
  const walQueue = useRef<Promise<unknown>>(Promise.resolve());
  const walBaseline = useRef<{
    layers: DocumentLayer[];
    tree: LayerTreeNode[];
    editingLayerId: string | undefined;
    editingSnapping: boolean;
    drawDraft: DrawDraft | null;
    cellDraft: typeof cellDraft;
    panelDraftKind: "json" | "wkt" | null;
    panelDraftFeatureId: string | undefined;
    panelDraftText: string | undefined;
  } | null>(null);
  // 仅在持久化数据或编辑草稿变化时触发全量恢复快照；纯 UI 选中/工具/普通弹窗切换不重写 50 MB 副本。
  const editingSnapping = editingLayerId ? snapping : false;
  const panelDraftKind =
    editingLayerId &&
    !featurePreview &&
    (draftModal === "json" || draftModal === "wkt") &&
    selectedId
      ? draftModal
      : null;
  const panelDraftFeatureId = panelDraftKind ? selectedId : undefined;
  const panelDraftText = panelDraftKind
    ? panelDraftKind === "json"
      ? propertyText
      : wktText
    : undefined;
  const editingSnappingRef = useRef(editingSnapping);
  editingSnappingRef.current = editingSnapping;
  const drawDraftRef = useRef(drawDraft);
  drawDraftRef.current = drawDraft;
  const cellDraftRef = useRef(cellDraft);
  cellDraftRef.current = cellDraft;
  const panelDraftKindRef = useRef(panelDraftKind);
  panelDraftKindRef.current = panelDraftKind;
  const panelDraftFeatureIdRef = useRef(panelDraftFeatureId);
  panelDraftFeatureIdRef.current = panelDraftFeatureId;
  const panelDraftTextRef = useRef(panelDraftText);
  panelDraftTextRef.current = panelDraftText;
  const scheduleRecoverySnapshot = useCallback((delayMs = 150) => {
    clearTimeout(recoveryTimer.current);
    recoveryTimer.current = setTimeout(() => {
      recoveryTimer.current = undefined;
      if (exitPending.current || busyRef.current) {
        if (!exitPending.current) recoveryPending.current = true;
        return;
      }
      recoveryPending.current = false;
      let content: TextContent;
      const seqAtCapture = walSeq.current;
      try {
        content = snapshotWorkspaceContent(
          currentLayers.current,
          currentTree.current,
          sessionRef.current,
        );
        const rev = peekRecoveryRevision(content);
        recoverySnapshotRev.current = rev ?? recoverySnapshotRev.current + 1;
        walBaseline.current = {
          layers: currentLayers.current,
          tree: currentTree.current,
          editingLayerId: editingLayerIdRef.current,
          editingSnapping: editingSnappingRef.current,
          drawDraft: drawDraftRef.current,
          cellDraft: cellDraftRef.current,
          panelDraftKind: panelDraftKindRef.current,
          panelDraftFeatureId: panelDraftFeatureIdRef.current,
          panelDraftText: panelDraftTextRef.current,
        };
        writeRecoveryJournal(content, undefined, currentLayers.current);
      } catch (reason) {
        setError("恢复副本保存失败：" + errorText(reason));
        return;
      }
      // debounce 后才准备安全元数据；传输队列只保留源引用，不保留完整正文。
      void persistSnapshot(content, false, seqAtCapture).catch(() =>
        setStatus("恢复副本保存失败"),
      );
    }, delayMs);
  }, []);
  useEffect(() => () => clearTimeout(recoveryTimer.current), []);
  useEffect(() => {
    if (
      !desktop ||
      !recoveryReady ||
      recoveryBlocked.current ||
      restoringSession.current ||
      exitPending.current
    )
      return;
    if (busy) {
      recoveryPending.current = true;
      clearTimeout(recoveryTimer.current);
      return;
    }
    const currentDurable = {
      layers,
      tree,
      editingLayerId,
      editingSnapping,
      drawDraft,
      cellDraft,
      panelDraftKind,
      panelDraftFeatureId,
      panelDraftText,
    };
    const prevDurable = walBaseline.current;
    if (
      prevDurable &&
      prevDurable.tree === tree &&
      prevDurable.editingLayerId === editingLayerId &&
      prevDurable.editingSnapping === editingSnapping &&
      prevDurable.drawDraft === drawDraft &&
      prevDurable.cellDraft === cellDraft &&
      prevDurable.panelDraftKind === panelDraftKind &&
      prevDurable.panelDraftFeatureId === panelDraftFeatureId &&
      prevDurable.panelDraftText === panelDraftText
    ) {
      if (
        prevDurable.layers === layers ||
        (prevDurable.layers.length === layers.length &&
          prevDurable.layers.every((layer, index) => layer === layers[index]))
      ) {
        return;
      }
      let totalFeatures = 0;
      for (const layer of layers) totalFeatures += layer.features.length;
      if (totalFeatures >= 2000) {
        const walOp = diffLayersForRecoveryWal(prevDurable.layers, layers, 64);
        if (walOp) {
          walBaseline.current = currentDurable;
          const rev = recoverySnapshotRev.current + 1;
          walSeq.current += 1;
          walQueue.current = walQueue.current
            .catch(() => {})
            .then(async () => {
              const ok = await api.recoveryWalAppend(rev, walOp);
              if (!ok) {
                if (!exitPending.current && !busyRef.current)
                  scheduleRecoverySnapshot(150);
                else if (!exitPending.current) recoveryPending.current = true;
              }
            })
            .catch(() => {
              if (!exitPending.current && !busyRef.current)
                scheduleRecoverySnapshot(150);
              else if (!exitPending.current) recoveryPending.current = true;
            });
          scheduleRecoverySnapshot(10_000);
          return;
        }
      }
    }
    scheduleRecoverySnapshot(150);
  }, [
    layers,
    tree,
    recoveryReady,
    editingLayerId,
    editingSnapping,
    drawDraft,
    cellDraft,
    panelDraftKind,
    panelDraftFeatureId,
    panelDraftText,
    scheduleRecoverySnapshot,
  ]);
  useEffect(() => {
    if (
      busy ||
      !recoveryPending.current ||
      !desktop ||
      !recoveryReady ||
      recoveryBlocked.current ||
      restoringSession.current ||
      exitPending.current
    )
      return;
    scheduleRecoverySnapshot();
  }, [busy, recoveryReady, scheduleRecoverySnapshot]);
  useEffect(() => {
    const handler = (event: BeforeUnloadEvent) => {
      if (!desktop && (Boolean(editingLayerId) || cellDraft !== null)) {
        event.preventDefault();
        event.returnValue = "";
      }
    };
    window.addEventListener("beforeunload", handler);
    return () => window.removeEventListener("beforeunload", handler);
  }, [editingLayerId, cellDraft]);
  useEffect(() => {
    setPage(0);
    setSearch("");
    setSelectedId(undefined);
    setTool("select");
    setEditingLayerId(undefined);
    setTableEditing(false);
    exportSaveLayerId.current = undefined;
    setDrawDraft(null);
    const session = restoringSession.current;
    if (session && session.layerId === activeId && !isGdbLayer(layers.find(layer => layer.id === activeId))) {
      restoringSession.current = undefined;
      setEditingLayerId(session.layerId);
      setSelectedId(session.selectedId);
      setTool(session.tool);
      setSnapping(session.snapping);
      setDrawDraft(session.drawDraft ?? null);
      setNodeCount(session.drawDraft?.coordinates.length ?? 0);
      setTableEditing(true);
      const layer = layers.find((l) => l.id === session.layerId);
      editingBaseline.current = layer
        ? {
            id: layer.id,
            features: session.history?.baseline?.features ?? layer.features,
            dirty: session.history?.baseline?.dirty ?? true,
            fieldNames:
              session.history?.baseline?.fieldNames ?? layer.fieldNames,
            schemaChanges: layer.schemaChanges,
          }
        : undefined;
      if (session.history)
        histories.current.set(session.layerId, {
          past: session.history.undo,
          future: session.history.redo,
          pastFields: session.history.undoFieldNames,
          futureFields: session.history.redoFieldNames,
        });
      if (session.cellDraft && layer) {
        const draft = session.cellDraft;
        const original = layer.features.find((f) => f.id === draft.featureId)
          ?.properties[draft.field];
        setCellDraft({
          ...draft,
          layerId: layer.id,
          original,
          isNull: draft.isNull,
          error: "",
        });
        setTableOpen(true);
        setSelectedId(draft.featureId);
      }
      if (session.panelDraft) {
        restoringPanel.current = session.panelDraft;
        setSelectedId(session.panelDraft.featureId);
        setModal(session.panelDraft.kind);
        if (session.panelDraft.kind === "json")
          setPropertyText(session.panelDraft.text);
        else setWktText(session.panelDraft.text);
      }
      setStatus("已恢复编辑模式与草稿，请继续编辑并保存");
    }
  }, [activeId]);
  useEffect(() => {
    const panel = restoringPanel.current;
    if (panel) {
      if (selected?.id === panel.featureId) {
        if (panel.kind === "json") setPropertyText(panel.text);
        else setWktText(panel.text);
        restoringPanel.current = undefined;
      }
      return;
    }
    if (modal === "json" || modal === "wkt") return;
    setPropertyText(JSON.stringify(selected?.properties ?? {}, null, 2));
    setWktText(selected?.geometry ? geometryToWkt(selected.geometry) : "");
  }, [selected]);
  async function task(action: () => Promise<void>) {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (e) {
      setError(errorText(e));
      setStatus("操作失败");
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }
  async function runToolboxAnalysis(
    request: ProcessingRequest,
  ): Promise<ProcessingOutcome> {
    if (!desktop) throw new Error("空间分析需要桌面版，请在 zGIS 应用中运行");
    if (busyRef.current || exitPending.current || !recoveryReady)
      throw new Error("请等待当前操作完成后再运行分析");
    if (editingLayerId || cellDraft || drawDraft || gestureActive || modal)
      throw new Error("请先完成当前操作并保存退出编辑，再运行空间分析");
    const definition = getAnalysisToolMeta(request.operation);
    if (!definition) throw new Error("未知分析工具");
    const source = currentLayers.current.find(
      (layer) => layer.id === request.sourceId,
    );
    const target = request.targetId
      ? currentLayers.current.find((layer) => layer.id === request.targetId)
      : undefined;
    if (!source || (request.targetId && !target))
      throw new Error("输入图层已移除，请重新选择");
    const input = request.selectedOnly
      ? source.id === activeId && selectedId
        ? source.features.filter((feature) => feature.id === selectedId)
        : []
      : source.features;
    if (!input.length) throw new Error("输入范围没有要素，请重新选择");
    const name = request.outputName.trim();
    if (!definition.report && (!name || name.length > 100))
      throw new Error("结果图层名称须为 1–100 个字符");
    busyRef.current = true;
    setBusy(true);
    const jobId = crypto.randomUUID();
    analysisJob.current = jobId;
    setBusyKind("analysis");
    const start = performance.now();
    setStatus(`正在运行${definition.label}…`);
    try {
      const useHandle =
        desktop && !request.selectedOnly && input === source.features;
      let raw: unknown;
      if (useHandle) {
        await waitForMcpSync();
        if (isMcpSynced()) {
          try {
            raw = await api.runAnalysisById(
              request.operation,
              request.parameters,
              source.id,
              target?.id,
              jobId,
            );
          } catch (reason) {
            if (!errorText(reason).includes("LAYER_NOT_SYNCED")) throw reason;
            raw = await api.runAnalysis(
              request.operation,
              request.parameters,
              input,
              target?.features,
              jobId,
            );
          }
        } else {
          raw = await api.runAnalysis(
            request.operation,
            request.parameters,
            input,
            target?.features,
            jobId,
          );
        }
      } else {
        raw = await api.runAnalysis(
          request.operation,
          request.parameters,
          input,
          target?.features,
          jobId,
        );
      }
      if (!raw || typeof raw !== "object" || Array.isArray(raw))
        throw new Error("分析结果结构无效");
      const result = raw as Record<string, unknown>;
      const explanation = explainAnalysisResult(result, {
        ...request, inputCount: input.length, targetCount: target?.features.length,
      });
      if (
        result.type === "FeatureCollection" &&
        Array.isArray(result.features)
      ) {
        const restored = restoreAnalysisSourceIds(
          request.operation,
          result,
          input,
        );
        const features = normalizeGeoFeatures(restored.features);
        const layer = makeLayer(
          /\.geojson$/i.test(name) ? name : `${name}.geojson`,
          features,
          "geojson",
          {
            displayName: name,
            dirty: true,
            warnings: [
              ...analysisLayerNotes(explanation),
              `${definition.label}结果；输入为当前已加载要素的独立副本，核对后可保存或导出。`,
            ],
          },
        );
        addLayers([layer]);
        setLayersOpen(true);
        setStatus(`${definition.label}完成：${features.length} 个结果要素`);
        return {
          explanation,
          featureCount: features.length,
          layerId: layer.id,
          layerName: name,
          durationMs: performance.now() - start,
        };
      }
      if (!definition.report)
        throw new Error("分析未返回矢量结果");
      setStatus(`${definition.label}完成`);
      return { report: result, explanation, location: request.operation === "topology_check" ? captureAnalysisLocation(source, input) : undefined, durationMs: performance.now() - start };
    } catch (reason) {
      setStatus(
        errorText(reason).includes("取消") ||
          errorText(reason).includes("CANCEL")
          ? `${definition.label}已取消`
          : `${definition.label}失败`,
      );
      throw reason;
    } finally {
      analysisJob.current = null;
      setBusyKind(null);
      setCancelling(false);
      busyRef.current = false;
      setBusy(false);
    }
  }
  function toggleToolbox() {
    if (busyRef.current) return;
    setToolboxMounted(true);
    setInspector(undefined);
    setStylePreview(undefined);
    setAgentOpen(false);
    setToolboxOpen((open) => !open);
  }
  function addLayers(imported: DocumentLayer[]) {
    if (cellDraft) {
      setError("请先应用或取消当前单元格编辑");
      return;
    }
    const group = insertionGroup.current;
    insertionGroup.current = undefined;
    setTree((old) => {
      let next = reconcileTree(
        old,
        [...currentLayers.current, ...imported].map((l) => l.id),
      );
      if (group)
        for (const layer of imported) {
          try {
            next = moveTreeNode(next, layer.id, group, "inside");
          } catch {}
        }
      return next;
    });
    setLayers((old) => [...old, ...imported]);
    setActiveId(imported[0]?.id);
    setFitNonce((n) => n + 1);
    setStatus(
      `已载入 ${imported.reduce((n, l) => n + l.features.length, 0)} 个要素`,
    );
  }
  async function importSelected(
    files: InputFile[],
    options?: ImportOptions,
    perFileOptions?: ImportOptions[],
  ) {
    await task(async () => {
      setStatus("解析中");
      setBusyKind("parse");
      let result: DocumentLayer[];
      try {
        result = await parseInWorker(files, options, perFileOptions);
      } catch (reason) {
        setPendingFiles(files);
        setModal("import");
        throw reason;
      } finally {
        setBusyKind(null);
        setCancelling(false);
      }
      addLayers(result);
      setPendingFiles([]);
      setModal(null);
    });
  }
  async function acceptFiles(files: InputFile[]) {
    if (editingLayerId) {
      setError("请先保存并退出当前图层编辑，再打开文件");
      return;
    }
    if (cellDraft) {
      setError("请先应用或取消当前单元格编辑");
      return;
    }
    if (!files.length) return;
    setPendingFiles(files);
    if (files.some((f) => /\.(csv|geojson|json)$/i.test(f.name))) {
      openModal("import");
    } else await importSelected(files);
  }
  function edit(
    features: GeoFeature[],
    fieldNames = active?.fieldNames,
    schemaChanges = active?.schemaChanges,
  ) {
    if (!active || busy || !editable) return;
    const history = histories.current.get(active.id) ?? {
      past: [],
      future: [],
    };
    history.pastFields ??= history.past.map(() => active.fieldNames ?? []);
    history.pastSchemas ??= history.past.map(() => active.schemaChanges ?? []);
    history.past.push(active.features);
    (history.pastFields ??= []).push(active.fieldNames ?? []);
    history.pastSchemas.push(active.schemaChanges ?? []);
    if (history.past.length > 30) {
      history.past.shift();
      history.pastFields.shift();
      history.pastSchemas.shift();
    }
    history.future = [];
    history.futureFields = [];
    history.futureSchemas = [];
    histories.current.set(active.id, history);
    setLayers((old) =>
      old.map((l) =>
        l.id === active.id
          ? { ...l, features, fieldNames, schemaChanges, dirty: true }
          : l,
      ),
    );
    refreshHistory((n) => n + 1);
  }
  function onGeometry(feature: GeoFeature, insert: boolean) {
    if (!active || !editable || busy) return false;
    const errors = validateGeometry(feature.geometry);
    if (errors.length) {
      setError(errors.join("；"));
      return false;
    }
    if (
      insert &&
      active.geometryType &&
      feature.geometry?.type !== active.geometryType
    ) {
      setError(`当前图层仅接受 ${active.geometryType} 几何`);
      return false;
    }
    if (insert)
      feature = {
        ...feature,
        properties: Object.fromEntries(
          fields
            .filter(
              (field) =>
                !active.db?.columns.some(
                  (c) => c.name === field && (c.generated || c.hasDefault),
                ),
            )
            .map((field) => [field, ""]),
        ),
      };
    edit(
      insert
        ? [...active.features, feature]
        : active.features.map((f) =>
            f.id === feature.id ? { ...f, geometry: feature.geometry } : f,
          ),
    );
    setSelectedId(feature.id);
    setError("");
    setStatus(
      insert
        ? "已新增要素，继续绘制或保存编辑"
        : "几何已更新，可撤销或保存编辑",
    );
    return true;
  }
  function history(direction: "undo" | "redo") {
    if (!active || busy || !editable || cellDraft || drawDraft || gestureActive)
      return;
    const h = histories.current.get(active.id);
    if (!h) return;
    h.pastFields ??= h.past.map(() => active.fieldNames ?? []);
    h.futureFields ??= h.future.map(() => active.fieldNames ?? []);
    h.pastSchemas ??= h.past.map(() => active.schemaChanges ?? []);
    h.futureSchemas ??= h.future.map(() => active.schemaChanges ?? []);
    const from = direction === "undo" ? h.past : h.future;
    const to = direction === "undo" ? h.future : h.past;
    const next = from.pop();
    const fromFields = direction === "undo" ? h.pastFields : h.futureFields;
    const nextFields = fromFields?.pop() ?? active.fieldNames;
    const nextSchema =
      (direction === "undo" ? h.pastSchemas : h.futureSchemas).pop() ?? [];
    if (next) {
      if (selectedId && !next.some((f) => f.id === selectedId))
        setSelectedId(undefined);
      to.push(active.features);
      if (direction === "undo")
        (h.futureFields ??= []).push(active.fieldNames ?? []);
      else (h.pastFields ??= []).push(active.fieldNames ?? []);
      (direction === "undo" ? h.futureSchemas : h.pastSchemas).push(
        active.schemaChanges ?? [],
      );
      setLayers((old) =>
        old.map((l) =>
          l.id === active.id
            ? {
                ...l,
                features: next,
                fieldNames: nextFields,
                schemaChanges: nextSchema,
                dirty:
                  editingBaseline.current?.id === active.id
                    ? editingBaseline.current.dirty ||
                      !sameFeatures(next, editingBaseline.current.features) ||
                      JSON.stringify(nextFields ?? []) !==
                        JSON.stringify(editingBaseline.current.fieldNames ?? [])
                    : true,
              }
            : l,
        ),
      );
      refreshHistory((n) => n + 1);
    }
  }
  function beginCell(feature: GeoFeature, field: string, fromMenu = false) {
    if (
      !active ||
      busy ||
      cellDraft ||
      drawDraft ||
      gestureActive ||
      (fromMenu ? !canEdit : !editable || !tableEditing)
    )
      return;
    if (fromMenu) {
      if (!editing) beginEditing();
      else setTableEditing(true);
    }
    const original = feature.properties[field];
    selectFeature(feature.id);
    setTool("select");
    setCellDraft({
      layerId: active.id,
      featureId: feature.id,
      field,
      original,
      text: cellText(original),
      isNull: false,
      error: "",
    });
    setCellConfirmation(false);
    cellDestination.current = null;
  }
  function leaveCell(destination?: { featureId: string; field?: string }) {
    if (!cellDraft) return true;
    if (
      destination?.featureId === cellDraft.featureId &&
      destination.field === cellDraft.field
    )
      return true;
    if (cellDraft.text === cellText(cellDraft.original) && !cellDraft.isNull) {
      setCellDraft(null);
      setCellConfirmation(false);
      cellDestination.current = null;
      return true;
    }
    cellDestination.current = destination ?? null;
    setCellConfirmation(true);
    return false;
  }
  function finishCellFocus(featureId: string, field: string) {
    const destination = cellDestination.current;
    cellDestination.current = null;
    setCellConfirmation(false);
    if (destination) setSelectedId(destination.featureId);
    requestAnimationFrame(() =>
      focusCell(
        destination?.featureId ?? featureId,
        destination?.field ?? field,
      ),
    );
  }
  function cancelCell() {
    const field = cellDraft?.field;
    const featureId = cellDraft?.featureId;
    setCellDraft(null);
    if (field && featureId) finishCellFocus(featureId, field);
  }
  const pendingCellFocus = useRef<{ layerId?: string; featureId: string; field: string } | undefined>(undefined);
  function focusCell(featureId: string, field: string) {
    pendingCellFocus.current = { layerId: activeId, featureId, field };
    const cells = document.querySelectorAll<HTMLElement>(".attribute-cell");
    const cell = Array.from(cells).find((c) => c.dataset.feature === featureId && c.dataset.field === field);
    if (cell) { cell.focus(); pendingCellFocus.current = undefined; }
  }
  function commitCell(direction = 0) {
    if (
      !cellDraft ||
      !active ||
      cellDraft.layerId !== active.id ||
      !editable ||
      busy
    )
      return;
    try {
      const unchanged =
        cellDraft.text === cellText(cellDraft.original) && !cellDraft.isNull;
      const value = unchanged
        ? cellDraft.original
        : parseCellValue(
            cellDraft.text,
            cellDraft.original == null ? "" : cellDraft.original,
            cellDraft.isNull,
          );
      const feature = active.features.find((f) => f.id === cellDraft.featureId);
      if (!feature) throw new Error("要素已不存在，请取消编辑后重新选择");
      if (
        JSON.stringify(value) !==
        JSON.stringify(feature.properties[cellDraft.field])
      )
        edit(
          active.features.map((f) =>
            f.id === feature.id
              ? {
                  ...f,
                  properties: { ...f.properties, [cellDraft.field]: value },
                }
              : f,
          ),
        );
      const fieldIndex = displayFields.indexOf(cellDraft.field);
      const nextField = displayFields[fieldIndex + direction];
      const oldField = cellDraft.field;
      setCellDraft(null);
      setError("");
      if (!unchanged) setStatus("属性已更新，源文件需保存");
      finishCellFocus(
        feature.id,
        direction && nextField ? nextField : oldField,
      );
    } catch (reason) {
      setCellDraft((d) => (d ? { ...d, error: errorText(reason) } : null));
    }
  }
  function renderCellInput() {
    if (!cellDraft) return null;
    return (
      <div
        className="cell-editor cell-editor-inline"
        onClick={(e) => e.stopPropagation()}
        onDoubleClick={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            cancelCell();
          } else if (e.key === "Enter") {
            e.preventDefault();
            commitCell();
          } else if (e.key === "Tab") {
            e.preventDefault();
            commitCell(e.shiftKey ? -1 : 1);
          }
        }}
      >
        <input
          autoFocus
          aria-label={t(`属性 ${cellDraft.field}`)}
          aria-invalid={Boolean(cellDraft.error)}
          value={cellDraft.isNull ? "NULL" : cellDraft.text}
          disabled={busy}
          onChange={(e) =>
            setCellDraft((d) =>
              d
                ? { ...d, text: e.target.value, isNull: false, error: "" }
                : null,
            )
          }
          onBlur={(e) => {
            const target = e.relatedTarget as HTMLElement | null;
            if (target?.closest(".cell-editor, .cell-confirmation")) return;
            const cell = target?.closest<HTMLElement>("td[data-field]");
            if (cell?.dataset.feature)
              leaveCell({
                featureId: cell.dataset.feature,
                field: cell.dataset.field,
              });
          }}
        />
      </div>
    );
  }
  function applyProperties() {
    if (!selected || !active || !editable || busy) return;
    try {
      const value: unknown = parseProperties(propertyText);
      if (!value || Array.isArray(value) || typeof value !== "object")
        throw new Error("属性必须是 JSON 对象");
      edit(
        active.features.map((f) =>
          f.id === selected.id
            ? { ...f, properties: value as Record<string, unknown> }
            : f,
        ),
      );
      setStatus("属性已更新");
      setPropertyText(JSON.stringify(value, null, 2));
      setError("");
    } catch (e) {
      setError(errorText(e));
    }
  }
  function applyWkt() {
    if (!selected || !active || !editable || busy) return;
    try {
      const json = geometryFromWkt(wktText);
      if (active.geometryType && json?.type !== active.geometryType)
        throw new Error(`当前图层仅接受 ${active.geometryType} 几何`);
      edit(
        active.features.map((f) =>
          f.id === selected.id ? { ...f, geometry: json } : f,
        ),
      );
      setStatus("几何已更新");
      setWktText(json ? geometryToWkt(json) : "");
      setError("");
    } catch (e) {
      setError(errorText(e));
    }
  }
  function beginEditing() {
    if (!active || !canEdit || busy || cellDraft) return;
    editingBaseline.current = {
      id: active.id,
      features: active.features,
      dirty: active.dirty,
      fieldNames: active.fieldNames,
      schemaChanges: active.schemaChanges,
    };
    setEditingLayerId(active.id);
    setTableEditing(true);
    setTool("select");
  }
  function finishEditing(id: string) {
    setEditingLayerId((current) => (current === id ? undefined : current));
    setTableEditing(false);
    setTool("pan");
    exportSaveLayerId.current = undefined;
    histories.current.delete(id);
    refreshHistory((n) => n + 1);
    sessionRef.current = undefined;
    setDrawDraft(null);
    setNodeCount(0);
    setCellDraft(null);
    setCellConfirmation(false);
    setCancelNonce((n) => n + 1);
    setModal(null);
    editingBaseline.current = undefined;
  }
  function hasEditingChanges() {
    if (!active || !editingBaseline.current) return false;
    const baseline = editingBaseline.current;
    return (
      !sameFeatures(active.features, baseline.features) ||
      JSON.stringify(active.fieldNames ?? []) !==
        JSON.stringify(baseline.fieldNames ?? []) ||
      JSON.stringify(active.schemaChanges ?? []) !==
        JSON.stringify(baseline.schemaChanges ?? []) ||
      active.dirty !== baseline.dirty
    );
  }
  function requestFinishEditing() {
    if (!active || !editing || busy || gestureActive) return;
    if (hasEditingChanges() || cellDraft || drawDraft) setModal("exit-edit");
    else finishEditing(active.id);
  }
  async function discardEditingChanges() {
    if (!active || !editingBaseline.current) return;
    const baseline = editingBaseline.current;
    const restored = layers.map((layer) =>
      layer.id === active.id
        ? {
            ...layer,
            features: baseline.features,
            dirty: baseline.dirty,
            fieldNames: baseline.fieldNames,
            schemaChanges: baseline.schemaChanges,
          }
        : layer,
    );
    setLayers(restored);
    currentLayers.current = restored;
    histories.current.delete(active.id);
    setSelectedId((id) =>
      restored
        .find((layer) => layer.id === active.id)
        ?.features.some((feature) => feature.id === id)
        ? id
        : undefined,
    );
    setModal(null);
    finishEditing(active.id);
    if (desktop) await writeSnapshot(restored, true);
    setStatus("已退出编辑，未保存修改已丢弃");
  }
  async function save(asNew = false, stopEditing = false) {
    if (active && isGdbLayer(active)) {
      if (busyRef.current) return;
      exportSaveLayerId.current = undefined;
      openModal("export");
      return;
    }
    if (
      drawDraft ||
      gestureActive ||
      (editable && !featurePreview && (modal === "json" || modal === "wkt"))
    ) {
      setError("请先完成或取消当前绘制、几何或属性草稿，再保存");
      return;
    }
    if (cellDraft) {
      setError("请先应用或取消当前单元格编辑");
      return;
    }
    if (!active) return;
    saveStopsEditing.current = stopEditing;
    if (Boolean(active.db)) {
      await task(async () => {
        await commitLayer(active);
        if (stopEditing) finishEditing(active.id);
        else markEditingSaved(active.id);
        if (desktop) await writeSnapshot(currentLayers.current);
      });
      return;
    }
    if (layerSource(active) === "workspace") {
      exportSaveLayerId.current = active.id;
      setExportMode("geojson");
      setExportCrs("EPSG:4326");
      setExportFilename(
        (active.displayName ?? active.name).replace(/\.[^.]+$/, "") +
          ".geojson",
      );
      setError("");
      setModal("export");
      return;
    }
    if (active.sourceKind === "shp") {
      await task(async () => {
        if (!desktop) throw new Error("SHP 保存仅在桌面版提供");
        if (!asNew && active.restored && !active.originalCrs)
          throw new Error(
            "旧恢复副本缺少 SHP 来源坐标系，请重新打开来源文件或另存为",
          );
        const result = asNew
          ? await api.saveShapefileFolder(
              active.features,
              (active.displayName ?? active.name).replace(/\.[^.]+$/, "") +
                ".shp",
              active.originalCrs ?? "EPSG:4326",
            )
          : await api.saveShapefileSource(active);
        if (!result) {
          setStatus("已取消另存，工作区仍保留");
          return;
        }
        applySavedFile(active, result, {
          zipMember: asNew ? undefined : active.zipMember,
        });
        if (editing) {
          if (stopEditing) finishEditing(active.id);
          else markEditingSaved(active.id);
        }
        setStatus(asNew ? "另存完成：SHP 文件组" : "源文件已保存");
        if (desktop) await writeSnapshot(currentLayers.current);
      });
      return;
    }
    await task(async () => {
      const saved = await saveDocument(active, asNew);
      if (!saved) return;
      if (editing) {
        if (stopEditing) finishEditing(active.id);
        else markEditingSaved(active.id);
      }
      if (desktop) await writeSnapshot(currentLayers.current);
    });
  }
  function markEditingSaved(id: string) {
    const layer = currentLayers.current.find((l) => l.id === id);
    if (layer)
      editingBaseline.current = {
        id,
        features: layer.features,
        dirty: false,
        fieldNames: layer.fieldNames,
        schemaChanges: layer.schemaChanges,
      };
    histories.current.delete(id);
    refreshHistory((n) => n + 1);
    if (sessionRef.current)
      sessionRef.current = { ...sessionRef.current, history: undefined };
    setStatus(
      layer?.db ? "数据库已提交，可继续编辑" : "源文件已保存，可继续编辑",
    );
  }
  function activateLayer(id: string) {
    if (cellDraft || gestureActive) return false;
    if (editingLayerId && id !== editingLayerId) {
      setError("请先保存并退出当前图层编辑，再切换图层");
      return false;
    }
    setActiveId(id);
    return true;
  }
  function requestNewLayer(groupId?: string) {
    if (editingLayerId) {
      setError("请先保存并退出当前图层编辑，再新建图层");
      return;
    }
    insertionGroup.current = groupId;
    openModal("new-layer");
  }
  function cancelDrawing() {
    setCancelNonce((n) => n + 1);
    setDrawDraft(null);
    setNodeCount(0);
    setTool("select");
  }
  function applySavedFile(
    doc: DocumentLayer,
    result: {
      sourceId: string;
      name: string;
      path: string;
      sourceHash: string;
    },
    metadata: Partial<DocumentLayer> = {},
  ) {
    assertWritableLayer(doc);
    const updated = {
      ...doc,
      ...metadata,
      sourceId: result.sourceId,
      sourcePath: result.path,
      sourceHash: result.sourceHash,
      name: result.name,
      dirty: false,
      restored: false,
      restoredFrom: undefined,
      warnings: [],
    };
    const syncSource = (layer: DocumentLayer) =>
      layer.id === doc.id
        ? updated
        : doc.sourceKind === "shp" &&
            Boolean(doc.zipMember) &&
            layer.zipMember !== doc.zipMember &&
            ((doc.sourcePath && layer.sourcePath === doc.sourcePath) ||
              (doc.sourceId && layer.sourceId === doc.sourceId)) &&
            (result.path === doc.sourcePath ||
              (!doc.sourcePath && result.sourceId === doc.sourceId))
          ? { ...layer, sourceHash: result.sourceHash }
          : layer;
    setLayers((old) => old.map(syncSource));
    currentLayers.current = currentLayers.current.map(syncSource);
    return updated;
  }
  async function saveDocument(
    doc: DocumentLayer,
    asNew = false,
  ): Promise<DocumentLayer | null> {
    assertWritableLayer(doc);
    if (
      !asNew &&
      doc.restored &&
      layerSource(doc) === "file" &&
      (!doc.originalCrs || (doc.sourceKind === "csv" && !doc.csvConfig))
    )
      throw new Error(
        "旧恢复副本缺少来源坐标系或 CSV 配置，请重新打开来源文件或另存为",
      );
    const content =
      doc.sourceKind === "csv"
        ? exportCsvContent(doc.features, {
            ...doc.csvConfig,
            mode: doc.csvConfig?.wktColumn ? "wkt" : "xy",
            crs: doc.originalCrs,
          })
        : exportGeoJSONContent(doc.features, doc.originalCrs);
    let updated = { ...doc, dirty: false, restored: false };
    const filename =
      doc.sourceKind === "csv"
        ? /\.csv$/i.test(doc.name)
          ? doc.name
          : doc.name + ".csv"
        : /\.(geojson|json)$/i.test(doc.name)
          ? doc.name
          : doc.name.replace(/\.(csv|shp)$/i, "") + ".geojson";
    if (desktop) {
      const result = await api.save(
        content,
        filename,
        asNew ? undefined : doc.sourceId,
        asNew ? undefined : doc.sourcePath,
        asNew ? undefined : doc.sourceHash,
        !asNew && Boolean(doc.sourceId || doc.sourcePath),
        asNew ? filename.split(".").pop()?.toLowerCase() : undefined,
      );
      if (!result) return null;
      updated = {
        ...updated,
        sourceId: result.sourceId,
        sourcePath: result.path,
        sourceHash: result.sourceHash,
        name: result.name,
      };
    } else download(content, filename);
    setLayers((old) =>
      old.map((layer) => (layer.id === doc.id ? updated : layer)),
    );
    currentLayers.current = currentLayers.current.map((layer) =>
      layer.id === doc.id ? updated : layer,
    );
    setStatus(asNew ? "保存完成" : "源文件已保存");
    return updated;
  }
  async function processExit() {
    await task(async () => {
      try {
        if (recoveryBlocked.current)
          throw new Error(
            "恢复文件加载失败，退出前请先处理恢复错误，避免覆盖原副本。",
          );
        await importAnalysisRef.current(true);
        await writeSnapshot(currentLayers.current);
        await configQueue.current;
        if (configError.current) throw new Error(configError.current);
        if (desktop) {
          if (updateToInstall.current)
            await api.installAppUpdate(updateToInstall.current);
          setModal(null);
          await getCurrentWindow().destroy();
        } else {
          exitPending.current = false;
          setModal(null);
        }
      } catch (reason) {
        exitPending.current = false;
        updateToInstall.current = null;
        throw reason;
      }
    });
  }
  async function saveWorkspaceLayer() {
    if (!active || exportSaveLayerId.current !== active.id) return;
    if (isGdbLayer(active)) {
      exportSaveLayerId.current = undefined;
      setError("GDB 图层只读，请使用导出生成新文件");
      return;
    }
    await task(async () => {
      const stem = exportFilename
        .trim()
        .replace(/\.(geojson|json|csv|shp|zip)$/i, "");
      if (!stem) throw new Error("请填写文件名");
      const sourceKind =
        exportMode === "shp"
          ? "shp"
          : exportMode === "geojson"
            ? "geojson"
            : "csv";
      const filename =
        stem +
        (sourceKind === "shp"
          ? ".shp"
          : sourceKind === "csv"
            ? ".csv"
            : ".geojson");
      const previousCsv =
        active.sourceKind === "csv" ? active.csvConfig : undefined;
      const geometryFields = new Set(
        [
          previousCsv?.wktColumn,
          previousCsv?.xColumn,
          previousCsv?.yColumn,
        ].filter(Boolean),
      );
      const businessFields = new Set(
        active.features
          .flatMap((feature) => Object.keys(feature.properties))
          .filter((field) => !geometryFields.has(field)),
      );
      function geometryColumn(base: string) {
        let name = base;
        for (let suffix = 2; businessFields.has(name); suffix++)
          name = `${base}_${suffix}`;
        return name;
      }
      const csvConfig: ImportOptions | undefined =
        sourceKind === "csv"
          ? exportMode === "xy"
            ? {
                geometryMode: "xy",
                xColumn: geometryColumn("X"),
                yColumn: geometryColumn("Y"),
                crs: exportCrs,
              }
            : {
                geometryMode: "wkt",
                wktColumn: geometryColumn("WKT"),
                crs: exportCrs,
              }
          : undefined;
      const content =
        sourceKind === "shp"
          ? undefined
          : sourceKind === "geojson"
            ? exportGeoJSONContent(active.features, exportCrs)
            : exportCsvContent(active.features, {
                ...previousCsv,
                ...csvConfig,
                mode: exportMode === "xy" ? "xy" : "wkt",
                crs: exportCrs,
              });
      if (desktop) {
        const result =
          sourceKind === "shp"
            ? await api.saveShapefileFolder(
                active.features,
                filename,
                exportCrs,
              )
            : await api.save(
                content!,
                filename,
                undefined,
                undefined,
                undefined,
                false,
                filename.split(".").pop(),
              );
        if (!result) {
          setStatus("已取消保存，工作区仍保留");
          return;
        }
        applySavedFile(active, result, {
          sourceKind,
          originalCrs: exportCrs,
          csvConfig,
          zipMember: undefined,
        });
      } else {
        if (!content) throw new Error("SHP 保存仅在桌面版提供");
        download(content, filename);
        // 浏览器下载无法关联可回写的路径，仍保留工作区图层与未保存状态。
        setStatus("已下载副本，图层仍仅在工作区");
        setModal(null);
        return;
      }
      if (editing) {
        if (saveStopsEditing.current) finishEditing(active.id);
        else markEditingSaved(active.id);
      }
      setStatus("源文件已保存");
      setModal(null);
      await writeSnapshot(currentLayers.current);
    });
  }
  async function doExport() {
    if (!active) return;
    await task(async () => {
      if (exportMode === "postgis") {
        if (!connectionId || !targetTable)
          throw new Error("请先连接数据库并填写目标表名");
        await api.exportDb(
          connectionId,
          targetSchema,
          targetTable,
          active.features,
        );
        setStatus("已创建目标表并写入");
      } else if (exportMode === "shp") {
        if (!desktop) throw new Error("SHP 导出仅在桌面版提供");
        const name =
          exportFilename.trim().replace(/\.(geojson|json|csv|shp|zip)$/i, "") +
          ".zip";
        const result = await api.exportShapefile(
          active.features,
          name,
          exportCrs,
        );
        if (!result) {
          setStatus("已取消导出");
          return;
        }
        setStatus("导出完成：SHP ZIP 已另存");
      } else {
        const content =
          exportMode === "geojson"
            ? exportGeoJSONContent(active.features, exportCrs)
            : exportCsvContent(active.features, {
                ...active.csvConfig,
                mode: exportMode === "xy" ? "xy" : "wkt",
                crs: exportCrs,
              });
        const name =
          exportFilename.trim().replace(/\.(geojson|json|csv)$/i, "") +
          (exportMode === "geojson" ? ".geojson" : ".csv");
        if (desktop) {
          const result = await api.save(content, name);
          if (!result) {
            setStatus("已取消导出");
            return;
          }
        } else download(content, name);
        setStatus("导出完成");
      }
      setModal(null);
      if (desktop) await writeSnapshot(currentLayers.current);
    });
  }
  async function loadDatabase() {
    await task(async () => {
      const info = dbLayers[dbIndex];
      if (!info) throw new Error("请选择数据表");
      const layer = {
        ...info,
        engine: dbEngine,
        geometryColumn:
          info.geometryKind === "wkt"
            ? dbWktColumn || info.geometryColumn
            : info.geometryColumn,
        geometryKind: info.geometryColumn
          ? info.geometryKind
          : ("wkt" as const),
        srid: info.geometryKind === "wkt" ? dbSrid : info.srid || 4326,
      };
      if (!layer.geometryColumn) throw new Error("请选择 WKT 文本列");
      const bbox =
        dbUseViewport && layer.geometryKind === "geometry" ? bounds : undefined;
      const result = await api.query(connectionId, layer, dbLimit, bbox);
      result.features.forEach((f) => {
        const problems = validateGeometry(f.geometry);
        if (problems.length) throw new Error(problems.join("；"));
      });
      const doc = makeLayer(
        `${layer.schema}.${layer.table}`,
        result.features,
        dbEngine,
        {
          fieldNames: layer.columns
            .filter(
              (c) =>
                c.name !== layer.geometryColumn &&
                !/geometry|geography/i.test(c.type),
            )
            .map((c) => c.name),
          dbBaseline:
            result.writable === false || !layer.keyColumns.length
              ? []
              : cloneFeatures(result.features),
          dbReadLimit: dbLimit,
          dbBounds: bbox,
          db: {
            sourceId: connectionSources.current.get(connectionId),
            connectionId,
            ...layer,
            keyColumns: result.writable === false ? [] : layer.keyColumns,
          },
          warnings: result.truncated
            ? [`已达到 ${dbLimit} 条读取上限，当前不是全表`]
            : [],
        },
      );
      dbBaselines.current.set(doc.id, cloneFeatures(doc.dbBaseline!));
      dbReadLimits.current.set(doc.id, dbLimit);
      if (bbox) dbBounds.current.set(doc.id, bbox);
      addLayers([doc]);

      setModal(null);
    });
  }
  function updateDatabaseLayer(
    id: string,
    update: (layer: DocumentLayer) => DocumentLayer,
  ) {
    setLayers((old) =>
      old.map((layer) => (layer.id === id ? update(layer) : layer)),
    );
    currentLayers.current = currentLayers.current.map((layer) =>
      layer.id === id ? update(layer) : layer,
    );
  }
  function registerDatabaseConnection(
    engine: "postgis" | "mysql",
    connectionId: string,
    sourceId?: string,
  ) {
    if (!connectionId || !sourceId) return;
    connectionSources.current.set(connectionId, sourceId);
    const key = `${engine}/${sourceId}`;
    const previous = recoveredConnections.current.get(key);
    recoveredConnections.current.set(key, Promise.resolve(connectionId));
    if (previous)
      void previous
        .then((id) => {
          if (id !== connectionId)
            return engine === "mysql"
              ? api.disconnectMysql(id)
              : api.disconnect(id);
        })
        .catch(() => {});
    const replaceConnection = (layer: DocumentLayer) =>
      layer.db?.sourceId === sourceId &&
      (layer.db.engine ?? "postgis") === engine
        ? {
            ...layer,
            db: { ...layer.db, connectionId },
            dbConnectionError: undefined,
            dbNeedsVerification: true,
          }
        : layer;
    setLayers((old) => old.map(replaceConnection));
    currentLayers.current = currentLayers.current.map(replaceConnection);
  }
  async function reconnectDatabaseLayer(
    doc: DocumentLayer,
  ): Promise<DocumentLayer> {
    if (!doc.db) throw new Error("图层没有数据库来源");
    const engine = doc.db.engine ?? "postgis";
    const sourceId = doc.db.sourceId;
    let acquiredConnection: string | undefined;
    let awaitingConnection: Promise<string> | undefined;
    const sourceKey = `${engine}/${sourceId}`;
    try {
      if (!sourceId)
        throw new Error(
          "旧恢复副本缺少原数据源标识，请重新添加原表并核对编辑；不会转为文件保存",
        );
      const key = `${engine}/${sourceId}`;
      let pending = recoveredConnections.current.get(key);
      if (!pending) {
        pending = (async () => {
          const sources = await (engine === "mysql"
            ? api.mysqlSources()
            : api.databaseSources());
          const source = sources.find((item) => item.id === sourceId);
          if (!source)
            throw new Error("原数据源不存在，请在数据源管理中恢复原配置");
          const password = await api.databaseSourcePassword(engine, sourceId);
          return (engine === "mysql" ? api.connectMysql : api.connect)({
            ...source,
            password: password ?? "",
          });
        })();
        recoveredConnections.current.set(key, pending);
        void pending.catch(() => {
          if (recoveredConnections.current.get(key) === pending)
            recoveredConnections.current.delete(key);
        });
      }
      awaitingConnection = pending;
      const connectionId = await pending;
      if (recoveredConnections.current.get(key) !== pending)
        return reconnectDatabaseLayer(
          currentLayers.current.find((layer) => layer.id === doc.id) ?? doc,
        );
      acquiredConnection = connectionId;
      if (!databaseRuntimeAlive.current)
        throw new Error("应用已关闭，已取消重连");
      connectionSources.current.set(connectionId, sourceId);
      const latest =
        currentLayers.current.find((layer) => layer.id === doc.id) ?? doc;
      const updated = {
        ...latest,
        db: { ...doc.db, connectionId },
        dbConnectionError: undefined,
        dbNeedsVerification: true,
      };
      updateDatabaseLayer(doc.id, (layer) => ({
        ...layer,
        db: updated.db,
        dbConnectionError: undefined,
        dbNeedsVerification: true,
      }));
      const refreshed = await refreshDatabaseLayer(updated);
      setStatus(
        refreshed.dbConnectionError ??
          "数据库已重连并刷新；保存前将核对原始记录",
      );
      return refreshed;
    } catch (reason) {
      const currentConnection = recoveredConnections.current.get(sourceKey);
      if (currentConnection && currentConnection !== awaitingConnection)
        return reconnectDatabaseLayer(
          currentLayers.current.find((layer) => layer.id === doc.id) ?? doc,
        );
      const message = `数据库连接或刷新失败，请重连：${errorText(reason)}。编辑已保留`;
      if (
        !acquiredConnection &&
        (!currentConnection || currentConnection === awaitingConnection)
      )
        recoveredConnections.current.delete(sourceKey);
      if (databaseRuntimeAlive.current) {
        updateDatabaseLayer(doc.id, (layer) => ({
          ...layer,
          db: { ...layer.db!, connectionId: acquiredConnection ?? "" },
          dbConnectionError: message,
          dbNeedsVerification: true,
        }));
        setError(message);
      }
      throw new Error(message);
    }
  }
  async function refreshDatabaseLayer(
    doc: DocumentLayer,
  ): Promise<DocumentLayer> {
    const db = doc.db!;
    const catalog = await (db.engine === "mysql"
      ? api.mysqlCatalog(db.connectionId)
      : api.databaseCatalog(db.connectionId));
    const table = catalog.tables.find(
      (table) => table.schema === db.schema && table.table === db.table,
    );
    if (!table) throw new Error("原表不存在，草稿已保留，请核对原数据源");
    const latest =
      currentLayers.current.find((layer) => layer.id === doc.id) ?? doc;
    if (latest.db?.connectionId !== db.connectionId) return latest;
    const schemaChanged =
      !sameDatabaseColumns(table.columns, db.columns) ||
      JSON.stringify(table.keyColumns) !== JSON.stringify(db.keyColumns);
    if (schemaChanged && (latest.dirty || latest.schemaChanges?.length))
      throw new Error("原表结构已变化，草稿已保留，请核对原表后再提交");
    const nextDb = {
      ...db,
      columns: table.columns,
      keyColumns: db.keyColumns.length ? table.keyColumns : [],
    };
    if (db.geometryKind === "geometry") {
      const geometryColumn = table.geometryColumns.find(
        (column) => column.name === db.geometryColumn,
      );
      if (!geometryColumn)
        throw new Error("来源几何列已变化，草稿已保留，请核对原表");
      if (
        geometryColumn.srid &&
        geometryColumn.srid !== db.srid &&
        latest.dirty
      )
        throw new Error("来源坐标系已变化，草稿已保留，请核对原表");
      nextDb.srid = geometryColumn.srid || db.srid;
    }
    const result = await api.query(
      db.connectionId,
      nextDb,
      doc.dbReadLimit ?? 10000,
      doc.dbBounds,
    );
    result.features.forEach((feature) => {
      const issues = validateGeometry(feature.geometry);
      if (issues.length) throw new Error(issues.join("；"));
    });
    const currentDoc =
      currentLayers.current.find((layer) => layer.id === doc.id) ?? latest;
    if (currentDoc.db?.connectionId !== db.connectionId) return currentDoc;
    if (result.writable === false) nextDb.keyColumns = [];
    if (!nextDb.keyColumns.length && currentDoc.dirty)
      throw new Error("原表不可写，编辑已保留，请核对主键与数据类型");
    // 截断重读不能推断缺行即删除；保留草稿并拒绝不完整的自动同步。
    if (result.truncated && currentDoc.dirty)
      throw new Error(
        "原表读取范围不足，无法完整刷新和核对；编辑已保留，请核对原表",
      );
    const synchronized = nextDb.keyColumns.length
      ? synchronizeDatabaseLayer(currentDoc, result.features)
      : {
          features: result.features,
          baseline: [],
          conflicts: false,
          conflictRecords: [],
        };
    setDatabaseConflicts((old) => {
      const next = { ...old };
      if (synchronized.conflicts)
        next[doc.id] = {
          remote: result.features,
          records: synchronized.conflictRecords,
        };
      else delete next[doc.id];
      return next;
    });
    if (synchronized.conflicts)
      setError("原表与本地编辑存在冲突，请选择保留的版本后同步；编辑已保留");
    const updated: DocumentLayer = {
      ...currentDoc,
      db: nextDb,
      features: synchronized.features,
      dbBaseline: synchronized.baseline,
      dbNeedsVerification: true,
      dbConnectionError: synchronized.conflicts
        ? "原表与本地编辑存在冲突，编辑已保留，请核对后再提交"
        : undefined,
      fieldNames: currentDoc.schemaChanges?.length
        ? currentDoc.fieldNames
        : table.columns
            .filter(
              (column) =>
                column.name !== db.geometryColumn &&
                !/geometry|geography/i.test(column.type),
            )
            .map((column) => column.name),
    };
    if (
      editingBaseline.current?.id === doc.id &&
      currentDoc.dbBaseline &&
      nextDb.keyColumns.length
    ) {
      const previousEditing = editingBaseline.current;
      const rebasedEditing = synchronizeDatabaseLayer(
        { ...currentDoc, features: previousEditing.features },
        result.features,
      );
      editingBaseline.current = {
        ...previousEditing,
        features: rebasedEditing.features,
      };
    }
    histories.current.delete(doc.id);
    refreshHistory((value) => value + 1);
    if (sessionRef.current?.layerId === doc.id)
      sessionRef.current = { ...sessionRef.current, history: undefined };
    dbBaselines.current.set(doc.id, cloneFeatures(updated.dbBaseline!));
    updateDatabaseLayer(doc.id, () => updated);
    return updated;
  }
  function sameDatabaseColumns(
    left: NonNullable<DocumentLayer["db"]>["columns"],
    right: NonNullable<DocumentLayer["db"]>["columns"],
  ) {
    const normalize = (columns: typeof left) =>
      columns.map((column) => ({
        name: column.name,
        type: column.type,
        nullable: column.nullable,
        generated: column.generated ?? false,
        hasDefault: column.hasDefault ?? false,
      }));
    return JSON.stringify(normalize(left)) === JSON.stringify(normalize(right));
  }
  async function applyDatabaseConflictChoices() {
    if (!active?.db || !activeDatabaseConflicts) return;
    const doc = active;
    const pending = activeDatabaseConflicts;
    await task(async () => {
      const current = await api.query(
        doc.db!.connectionId,
        doc.db!,
        doc.dbReadLimit ?? 10000,
        doc.dbBounds,
      );
      try {
        assertDatabaseUnchanged(pending.remote, current.features);
        assertDatabaseUnchanged(current.features, pending.remote);
      } catch {
        await refreshDatabaseLayer(doc);
        setConflictChoices({});
        setError("数据库在选择期间再次变化，请重新选择版本");
        return;
      }
      const resolved = resolveDatabaseConflicts(
        doc,
        current.features,
        conflictChoices,
      );
      const updated = {
        ...doc,
        features: resolved.features,
        dbBaseline: resolved.baseline,
        dbConnectionError: undefined,
        dirty:
          databaseChanges(resolved.baseline, resolved.features).length > 0 ||
          Boolean(doc.schemaChanges?.length),
        dbNeedsVerification: true,
      };
      updateDatabaseLayer(doc.id, () => updated);
      dbBaselines.current.set(doc.id, cloneFeatures(resolved.baseline));
      try { await commitLayer(updated); }
      catch (reason) {
        setModal(null);
        await refreshDatabaseLayer(updated).catch(() => {});
        throw reason;
      }
      setDatabaseConflicts(old => { const next = { ...old }; delete next[doc.id]; return next; });
      if (editing) markEditingSaved(doc.id);
      setModal(null);
      setError("");
      setStatus("冲突已按所选版本同步");
      if (desktop) await writeSnapshot(currentLayers.current);
    });
  }
  async function verifyRecoveredDatabase(
    doc: DocumentLayer,
    before: GeoFeature[],
  ) {
    const db = doc.db!;
    const catalog = await (db.engine === "mysql"
      ? api.mysqlCatalog(db.connectionId)
      : api.databaseCatalog(db.connectionId));
    const table = catalog.tables.find(
      (table) => table.schema === db.schema && table.table === db.table,
    );
    if (
      !table ||
      JSON.stringify(table.keyColumns) !== JSON.stringify(db.keyColumns) ||
      !sameDatabaseColumns(table.columns, db.columns)
    )
      throw new Error("原表结构已变化，编辑已保留，请核对原表后再提交");
    const current = await api.query(
      db.connectionId,
      db,
      doc.dbReadLimit ?? 10000,
      doc.dbBounds,
    );
    try {
      assertDatabaseUnchanged(before, current.features);
    } catch (reason) {
      if (current.truncated)
        throw new Error(
          "原记录发生变化或读取范围不足，无法完整核对原记录；编辑已保留，请核对原表",
        );
      throw reason;
    }
  }
  async function commitLayer(doc: DocumentLayer): Promise<DocumentLayer> {
    if (doc.db && !doc.db.connectionId) doc = await reconnectDatabaseLayer(doc);
    if (
      !doc.db ||
      !doc.db.keyColumns.length ||
      doc.dbCommitUncertain ||
      uncertainDocs.has(doc.id)
    )
      throw new Error("当前副本不可提交，请重新载入来源");
    const before = doc.dbBaseline ?? dbBaselines.current.get(doc.id);
    if (!before) throw new Error("提交基线缺失，请重新载入来源");
    if (doc.dbNeedsVerification) {
      try {
        await verifyRecoveredDatabase(doc, before);
      } catch (reason) {
        const message = errorText(reason);
        if (/连接|connection|断开|超时/i.test(message)) {
          recoveredConnections.current.delete(
            `${doc.db.engine ?? "postgis"}/${doc.db.sourceId}`,
          );
          updateDatabaseLayer(doc.id, (layer) => ({
            ...layer,
            db: { ...layer.db!, connectionId: "" },
            dbConnectionError: "核验连接失败，请重连；编辑已保留",
          }));
        }
        if (/修改|删除|冲突/.test(message)) await refreshDatabaseLayer(doc).catch(() => {});
        throw reason;
      }
    }
    const changes = databaseChanges(before, doc.features);
    const schemaChanges = doc.schemaChanges ?? [];
    if (!changes.length && !schemaChanges.length) {
      const updated = { ...doc, dirty: false, dbConnectionError: undefined };
      setLayers((old) =>
        old.map((layer) => (layer.id === doc.id ? updated : layer)),
      );
      currentLayers.current = currentLayers.current.map((layer) =>
        layer.id === doc.id ? updated : layer,
      );
      setStatus("没有待提交修改");
      return updated;
    }
    const blockRetry = (message: string) => {
      setUncertainDocs((old) => new Set([...old, doc.id]));
      updateDatabaseLayer(doc.id, (layer) => ({
        ...layer,
        dbCommitUncertain: true,
        warnings: [...(layer.warnings ?? []), message],
      }));
    };
    try {
      await api.commit(doc.db.connectionId, doc.db, changes, schemaChanges);
    } catch (reason) {
      if (
        /结果待核对|字段结构已提交|未确认|超时|回滚结果/.test(errorText(reason))
      )
        blockRetry(
          "提交结果待核对，请重新载入来源后核对数据；当前副本禁止重复提交。",
        );
      throw reason;
    }
    const nextColumns = doc.db.columns.map((c) => ({ ...c }));
    for (const change of schemaChanges) {
      if (change.kind === "add")
        nextColumns.push({
          name: change.name,
          type: "character varying(255)",
          nullable: true,
        });
      else if (change.kind === "rename") {
        const c = nextColumns.find((c) => c.name === change.name);
        if (c) c.name = change.newName!;
      } else {
        const index = nextColumns.findIndex((c) => c.name === change.name);
        if (index >= 0) nextColumns.splice(index, 1);
      }
    }
    const nextDb = { ...doc.db, columns: nextColumns };
    const result = await api
      .query(
        doc.db.connectionId,
        nextDb,
        doc.dbReadLimit ?? dbReadLimits.current.get(doc.id) ?? 10000,
        doc.dbBounds ?? dbBounds.current.get(doc.id),
      )
      .then((result) => {
        result.features.forEach((feature) => {
          const problems = validateGeometry(feature.geometry);
          if (problems.length) throw new Error(problems.join("；"));
        });
        return result;
      })
      .catch((reason) => {
        blockRetry(
          "提交已成功，但重读失败。请重新载入来源；当前副本禁止重复提交。",
        );
        throw new Error("提交已成功，重读失败：" + errorText(reason));
      });
    dbBaselines.current.set(doc.id, cloneFeatures(result.features));
    histories.current.delete(doc.id);
    const updated = {
      ...doc,
      db: nextDb,
      dbBaseline: cloneFeatures(result.features),
      dbNeedsVerification: doc.dbNeedsVerification,
      dbConnectionError: undefined,
      dbCommitUncertain: false,
      schemaChanges: [],
      fieldNames: nextColumns
        .filter(
          (c) =>
            c.name !== nextDb.geometryColumn &&
            !/geometry|geography/i.test(c.type),
        )
        .map((c) => c.name),
      features: result.features,
      dirty: false,
      warnings: result.truncated
        ? [
            `已达到 ${doc.dbReadLimit ?? dbReadLimits.current.get(doc.id) ?? 10000} 条读取上限，当前不是全表`,
          ]
        : [],
    };
    setLayers((old) =>
      old.map((layer) => (layer.id === doc.id ? updated : layer)),
    );
    setStatus(`已提交 ${changes.length} 条变更`);
    currentLayers.current = currentLayers.current.map((layer) =>
      layer.id === doc.id ? updated : layer,
    );
    return updated;
  }
  async function closeLayer(targetId = active?.id) {
    if (!targetId || !currentLayers.current.some((layer) => layer.id === targetId)) return;
    dismissPublicationLayers([targetId]);
    await task(async () => {
      const next = currentLayers.current.filter((l) => l.id !== targetId);
      if (desktop)
        await writeSnapshot(next, sessionRef.current?.layerId === targetId);
      if (targetId === editingLayerId) {
        finishEditing(targetId);
        editingBaseline.current = undefined;
        setGestureActive(false);
      }
      if (cellDraft?.layerId === targetId) setCellDraft(null);
      setLayers(next);
      currentLayers.current = next;
      histories.current.delete(targetId);
      dbBaselines.current.delete(targetId);
      dbBounds.current.delete(targetId);
      dbReadLimits.current.delete(targetId);
      if (activeId === targetId) {
        setSelectedId(undefined);
        setActiveId(next[0]?.id);
      }
      setClosingLayerId(undefined);
      setModal(null);
    });
  }
  const fields = useMemo(() => {
    const names = new Set(active?.fieldNames ?? []);
    for (const feature of active?.features ?? [])
      for (const name of Object.keys(feature.properties)) names.add(name);
    return [...names];
  }, [active?.features, active?.fieldNames]);
  const savedOrder = columnOrders[activeId ?? ""] ?? [];
  const displayFields = [
    ...savedOrder.filter((field) => fields.includes(field)),
    ...fields.filter((field) => !savedOrder.includes(field)),
  ];
  const columnKeys = [
    "index",
    "geometry",
    ...displayFields.map((field) => `field:${field}`),
  ];
  const widths = columnWidths[activeId ?? ""];
  function resetColumnWidths() {
    if (!activeId) return;
    setColumnWidths((old) => {
      const next = { ...old };
      delete next[activeId];
      return next;
    });
  }
  function resizeColumn(key: string, width: number, header: HTMLElement) {
    if (!activeId) return;
    const measured = Object.fromEntries(
      [...header.parentElement!.children].map((el, index) => [
        columnKeys[index],
        el.getBoundingClientRect().width,
      ]),
    );
    setColumnWidths((old) => ({
      ...old,
      [activeId]: { ...measured, ...old[activeId], [key]: Math.max(48, width) },
    }));
  }
  function renderColumnResizer(key: string, label: string) {
    return (
      <span
        className="column-resizer"
        role="separator"
        aria-label={t(`调整 ${label} 列宽`)}
        aria-orientation="vertical"
        aria-valuemin={48}
        aria-valuenow={
          widths?.[key] == null ? undefined : Math.round(widths[key])
        }
        tabIndex={0}
        onClick={(e) => e.stopPropagation()}
        onDoubleClick={(e) => {
          e.stopPropagation();
          resetColumnWidths();
        }}
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.preventDefault();
          e.stopPropagation();
          e.currentTarget.focus();
          columnResize.current = {
            x: e.clientX,
            width: e.currentTarget.parentElement!.getBoundingClientRect().width,
          };
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          if (
            !columnResize.current ||
            !e.currentTarget.hasPointerCapture(e.pointerId)
          )
            return;
          resizeColumn(
            key,
            columnResize.current.width + e.clientX - columnResize.current.x,
            e.currentTarget.parentElement!,
          );
        }}
        onLostPointerCapture={() => {
          columnResize.current = null;
        }}
        onPointerUp={(e) => {
          if (e.currentTarget.hasPointerCapture(e.pointerId))
            e.currentTarget.releasePointerCapture(e.pointerId);
        }}
        onKeyDown={(e) => {
          if (e.key === "Home") {
            e.preventDefault();
            resetColumnWidths();
          }
          if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
          e.preventDefault();
          e.stopPropagation();
          const header = e.currentTarget.parentElement!;
          resizeColumn(
            key,
            header.getBoundingClientRect().width +
              (e.key === "ArrowRight" ? 16 : -16),
            header,
          );
        }}
      />
    );
  }
  useEffect(() => {
    const timer = setTimeout(() => setSearchQuery(search), 120);
    return () => clearTimeout(timer);
  }, [search]);
  const { filtered, searching } = useAttributeSearch(active?.features, searchQuery);
  const pageSize = 100;
  const totalPages = Math.max(1, Math.ceil(filtered.length / pageSize));
  const effectivePage = searching ? page : Math.min(page, totalPages - 1);
  const shown = filtered.slice(
    effectivePage * pageSize,
    (effectivePage + 1) * pageSize,
  );
  useEffect(() => {
    if (!searching && page !== effectivePage) setPage(effectivePage);
  }, [page, effectivePage, searching]);
  const selectedRow = useRef<HTMLTableRowElement>(null);
  useLayoutEffect(() => {
    document
      .querySelector(".table-scroll")
      ?.scrollTo({ top: 0, behavior: "instant" });
  }, [activeId, effectivePage, search, tableOpen]);
  useEffect(() => {
    const timer = setTimeout(() => {
      void loadProcessingToolbox();
    }, 50);
    return () => clearTimeout(timer);
  }, []);
  const locatedSearchQuery = useRef(searchQuery);
  const locatedTableNonce = useRef(tableLocateNonce);
  useEffect(() => {
    if (searching) return;
    const queryChanged = locatedSearchQuery.current !== searchQuery;
    locatedSearchQuery.current = searchQuery;
    const explicitLocate = locatedTableNonce.current !== tableLocateNonce;
    locatedTableNonce.current = tableLocateNonce;
    if ((queryChanged && !explicitLocate) || !tableOpen || !selectedId) return;
    const index = filtered.findIndex((feature) => feature.id === selectedId);
    if (index >= 0) setPage(Math.floor(index / pageSize));
  }, [selectedId, activeId, tableOpen, tableLocateNonce, filtered, searching]);
  useLayoutEffect(() => {
    const pending = pendingCellFocus.current;
    if (pending?.layerId !== activeId) pendingCellFocus.current = undefined;
    else if (!searching && pending && tableOpen) focusCell(pending.featureId, pending.field);
  }, [filtered, searching, effectivePage, tableOpen, activeId]);
  useLayoutEffect(() => {
    const row = selectedRow.current;
    const viewport = row?.closest<HTMLDivElement>(".table-scroll");
    if (
      !row ||
      !viewport ||
      !tableOpen ||
      cellDraft ||
      context?.kind === "record" ||
      context?.kind === "map"
    )
      return;
    let frame = 0;
    let timer: ReturnType<typeof setTimeout>;
    const center = () => {
      const headerHeight = viewport.querySelector("thead")?.offsetHeight ?? 0;
      const rowBounds = row.getBoundingClientRect();
      const viewportBounds = viewport.getBoundingClientRect();
      const target =
        viewport.scrollTop +
        rowBounds.top +
        rowBounds.height / 2 -
        viewportBounds.top -
        viewport.clientTop -
        (viewport.clientHeight + headerHeight) / 2;
      viewport.scrollTo({ top: target, behavior: "instant" });
    };
    // A table click may be the first half of a double-click; do not move its
    // target before the second click. Map selections position immediately.
    const schedule = () => {
      clearTimeout(timer);
      cancelAnimationFrame(frame);
      if (centerImmediately.current) center();
      else
        timer = setTimeout(() => {
          frame = requestAnimationFrame(center);
        }, 400);
    };
    schedule();
    const observer = new ResizeObserver(schedule);
    observer.observe(viewport);
    const header = viewport.querySelector("thead");
    if (header) observer.observe(header);
    return () => {
      observer.disconnect();
      clearTimeout(timer);
      cancelAnimationFrame(frame);
    };
  }, [
    selectedId,
    page,
    tableOpen,
    tableLocateNonce,
    Boolean(cellDraft),
    tableMaximized,
    context?.kind,
  ]);
  const activeDatabaseConflicts = active
    ? databaseConflicts[active.id]
    : undefined;
  const h = active ? histories.current.get(active.id) : undefined;
  const canEdit =
    Boolean(active) &&
    !isGdbLayer(active) &&
    (!active?.db ||
      (Boolean(active.db?.keyColumns.length) &&
        !uncertainDocs.has(active.id!) &&
        !active.dbCommitUncertain));
  const editable = canEdit && editing;
  const sourceSaveState = active
    ? isGdbLayer(active) ? "GDB 只读快照"
    : layerSource(active) === "workspace"
      ? "仅工作区副本"
      : layerSource(active) === "database"
        ? active.dbCommitUncertain
          ? "数据库提交待核对"
          : active.dbConnectionError || !active.db?.connectionId
            ? "数据库待重连或核对"
            : active.dirty
              ? "数据库未提交"
              : "数据库已同步"
        : active.dirty
          ? "源文件未保存"
          : "源文件已保存"
    : "";
  let draftSummary = "";
  let draftError = "";
  if (modal === "json" || modal === "wkt") {
    try {
      draftSummary =
        modal === "json"
          ? `${Object.keys(parseProperties(propertyText)).length} 个字段`
          : (geometryFromWkt(wktText)?.type ?? "空几何");
    } catch (reason) {
      draftError = errorText(reason);
    }
  }
  const fieldSummary = useMemo(() => {
    const summaries = new Map<string, string>();
    return (field: string) => {
      const cached = summaries.get(field);
      if (cached !== undefined) return cached;
      const types = new Set<string>();
      let empty = 0;
      const features = active?.features ?? [];
      for (const feature of features) {
        const value = feature.properties[field];
        if (value == null || value === "") empty++;
        if (value != null)
          types.add(
            Array.isArray(value)
              ? "数组"
              : typeof value === "object"
                ? "对象"
                : typeof value === "number"
                  ? "数值"
                  : typeof value === "boolean"
                    ? "布尔"
                    : "文本",
          );
      }
      const summary = `${[...types].map(value => t(value)).join(" / ") || t("空值")} · ${features.length} 条 · ${empty} 空值`;
      summaries.set(field, summary);
      return summary;
    };
  }, [active?.features, locale]);
  useEffect(() => setContext(undefined), [activeId, modal, busy]);

  function copyText(text: string) {
    if (!navigator.clipboard) {
      setError("无法访问剪贴板，请选中文本后复制");
      return;
    }
    void navigator.clipboard.writeText(text).then(
      () => setStatus("已复制"),
      () => setError("无法访问剪贴板，请选中文本后复制"),
    );
  }
  function openRecordContext(
    anchor: ContextMenuAnchor,
    feature: GeoFeature,
    field?: string,
  ) {
    if (!active) return;
    if (
      !busy &&
      !cellDraft &&
      (tool === "pan" || tool === "select" || tool === "modify")
    )
      selectFeature(feature.id);
    setContext({
      kind: "record",
      anchor,
      layerId: active.id,
      featureId: feature.id,
      field,
    });
  }
  const contextFeature =
    context &&
    (context.kind === "record" || context.kind === "map") &&
    context.layerId === activeId
      ? active?.features.find((feature) => feature.id === context.featureId)
      : undefined;
  const contextBlocked = busy || Boolean(cellDraft);
  const sketching =
    tool === "Point" || tool === "LineString" || tool === "Polygon";
  const inspectorLayer = layers.find(layer => layer.id === inspector?.layerId);
  const displayMapLayers = useMemo(() => stylePreview && inspectorLayer
    ? mapLayers.map(layer => layer.id === inspectorLayer.id ? { ...layer, ...stylePreview } : layer)
    : mapLayers, [mapLayers, stylePreview, inspectorLayer]);
  function openInspector(id: string) {
    if (busy || cellDraft || gestureActive || !activateLayer(id)) return;
    setStylePreview(undefined); setToolboxOpen(false); setAgentOpen(false);
    setInspector(old => ({ layerId: id, nonce: (old?.nonce ?? 0) + 1 }));
  }
  const uiCommands = createUiCommands({ layer: active,
    blockedReason: busy || modal || gestureActive || cellDraft ? "请先完成当前操作" : undefined,
    analysisBlockedReason: !desktop ? "空间分析需要桌面版，请在 zGIS 应用中运行" : editingLayerId ? "请先结束编辑" : undefined,
    style: () => { if(active) openInspector(active.id); },
    fit: () => setFitNonce(n => n + 1),
    analysis: id => { setAnalysisFocus(undefined); setInspector(undefined); setStylePreview(undefined); setAgentOpen(false); setToolboxMounted(true); setToolboxOpen(true); setRequestedTool(old => ({id, nonce:(old?.nonce??0)+1})); }
  });
  useEffect(() => {
    if (inspector && (!inspectorLayer || inspector.layerId !== activeId)) { setInspector(undefined); setStylePreview(undefined); }
  }, [inspector, inspectorLayer, activeId]);
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (primaryModifier(event) && event.key.toLowerCase() === "k" && !document.querySelector("dialog[open]") && !busy && !modal && !gestureActive && !cellDraft) {
        event.preventDefault(); setCommandOpen(true);
      }
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [busy, modal, gestureActive, cellDraft]);
  const renderMapTool = (item: (typeof tools)[number]) => (
    <IconButton
      key={item.value}
      label={item.label}
      disabled={
        !active ||
        (item.value !== "select" && item.value !== "pan" && !editable) ||
        Boolean(cellDraft) ||
        gestureActive ||
        busy ||
        (active?.geometryType !== undefined &&
          ["Point", "LineString", "Polygon"].includes(item.value) &&
          item.value !== active.geometryType)
      }
      active={tool === item.value}
      onClick={() => {
        if (drawDraft && item.value !== tool) {
          setError("请先完成或取消当前绘制");
          return;
        }
        setTool(item.value);
      }}
    >
      <item.icon />
    </IconButton>
  );
  useEffect(() => {
    const handler = (event: KeyboardEvent) => {
      if (
        (event.target as Element)?.closest(
          "input, textarea, select, [contenteditable=true]",
        ) ||
        document.querySelector("dialog[open]") ||
        modal ||
        busy ||
        gestureActive
      )
        return;
      if (primaryModifier(event)) {
        if (event.key.toLowerCase() === "z") {
          event.preventDefault();
          if (drawDraft && !event.shiftKey) setUndoNodeNonce((n) => n + 1);
          else history(event.shiftKey ? "redo" : "undo");
        } else if (event.key.toLowerCase() === "y") {
          event.preventDefault();
          history("redo");
        } else if (event.key.toLowerCase() === "s") {
          event.preventDefault();
          void save();
        }
      } else if (
        (event.key === "Delete" || (isMacOS && event.key === "Backspace")) &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey &&
        editable &&
        selected &&
        !drawDraft &&
        !cellDraft
      ) {
        event.preventDefault();
        openModal("delete");
      } else if (
        event.key === "Escape" &&
        editable &&
        sketching &&
        !drawDraft
      ) {
        event.preventDefault();
        setTool("select");
      }
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [
    active,
    selected,
    editable,
    busy,
    modal,
    cellDraft,
    drawDraft,
    gestureActive,
    tool,
  ]);
  const contextItems: ContextMenuItem[] = [];
  function contextAction(
    id: string,
    label: string,
    action: () => void,
    disabled = false,
    danger = false,
    title?: string,
  ) {
    contextItems.push({ id, label, onSelect: action, disabled, danger, title });
  }
  if (context?.kind === "text") {
    contextAction("copy-text", "复制", () => copyText(context.text));
  } else if (context?.kind === "field") {
    contextAction("copy-name", "复制字段名", () => copyText(context.field));
    if (tableEditing) {
      contextItems.push({ id: "field-separator", separator: true });
      contextAction(
        "add-field",
        "添加字段",
        () => {
          if (!editing) beginEditing();
          openModal("field");
        },
        contextBlocked || sketching || !canEdit,
        false,
        undefined,
      );
      contextAction(
        "rename-field",
        "重命名字段",
        () => {
          if (!editing) beginEditing();
          setFieldTarget(context.field);
          setNewField(context.field);
          openModal("rename-field");
        },
        contextBlocked || sketching || !canEdit,
      );
      contextAction(
        "delete-field",
        "删除字段",
        () => {
          if (!editing) beginEditing();
          setFieldTarget(context.field);
          openModal("delete-field");
        },
        contextBlocked || sketching || !canEdit,
        true,
      );
    }
  } else if (context?.kind === "record" && contextFeature) {
    const feature = contextFeature;
    const blocked = contextBlocked || sketching || feature.id !== selectedId;
    contextAction(
      "fit-feature",
      "定位到要素",
      () => setFeatureFitNonce((n) => n + 1),
      blocked || !feature.geometry,
    );
    contextItems.push({ id: "locate-separator", separator: true });
    contextAction(
      "json-preview",
      "JSON属性预览",
      () => {
        openModal("json");
        setFeaturePreview(true);
      },
      blocked,
    );
    contextAction(
      "wkt-preview",
      "WKT几何预览",
      () => {
        openModal("wkt");
        setFeaturePreview(true);
      },
      blocked || !feature.geometry,
    );
    contextItems.push({ id: "copy-separator", separator: true });
    contextAction(
      "copy-value",
      "复制单元格",
      () => {
        if (context.field !== undefined)
          copyText(
            feature.properties[context.field] === null
              ? "NULL"
              : stringify(feature.properties[context.field]),
          );
      },
      context.field === undefined,
    );
    contextAction("copy-properties", "复制JSON属性", () =>
      copyText(JSON.stringify(feature.properties, null, 2)),
    );
    contextAction(
      "copy-wkt",
      "复制WKT几何",
      () => copyText(geometryToWkt(feature.geometry!)),
      !feature.geometry,
    );
    if (tableEditing) {
      contextItems.push({ id: "delete-separator", separator: true });
      contextAction(
        "delete-feature",
        "删除要素",
        () => openModal("delete"),
        blocked || !editable,
        true,
      );
    }
  } else if (context) {
    if (context.kind === "map") {
      contextAction("copy-coordinate", "复制经纬度", () =>
        copyText(
          context.coordinate.map((value) => value.toFixed(6)).join(", "),
        ),
      );
      contextAction(
        "fit-layer",
        "缩放至图层",
        () => setFitNonce((n) => n + 1),
        !active?.features.some((feature) => feature.geometry) ||
          contextBlocked ||
          sketching,
      );
      contextAction(
        "open-table",
        "打开属性表",
        () => {
          setTableOpen(true);
          setTableMaximized(false);
        },
        !active || contextBlocked,
      );
      if (sketching) {
        contextItems.push({ id: "draw-separator", separator: true });
        contextAction(
          "finish-draw",
          "完成绘制",
          () => setFinishNonce((n) => n + 1),
          !editable ||
            busy ||
            nodeCount <
              (tool === "Polygon" ? 3 : tool === "LineString" ? 2 : 1),
        );
        contextAction("cancel-draw", "取消绘制", cancelDrawing, busy);
      } else {
        contextItems.push({ id: "navigation-separator", separator: true });
        contextAction("pan", "手形平移", () => setTool("pan"), contextBlocked);
        contextAction(
          "select",
          "选择要素",
          () => setTool("select"),
          contextBlocked || !active,
        );
        contextAction(
          "clear-selection",
          "清除选择",
          () => selectFeature(undefined),
          contextBlocked || !selected,
        );
      }
    }
    if (contextFeature) {
      contextItems.push({ id: "feature-separator", separator: true });
      const feature = contextFeature;
      const featureBlocked =
        contextBlocked || sketching || feature.id !== selectedId;
      contextAction(
        "fit-feature",
        "定位到要素",
        () => setFeatureFitNonce((n) => n + 1),
        featureBlocked || !feature.geometry,
      );
      contextAction(
        "json",
        "JSON 属性…",
        () => openModal("json"),
        featureBlocked,
      );
      contextAction("wkt", "WKT 几何…", () => openModal("wkt"), featureBlocked);
      contextAction("copy-properties", "复制属性 JSON", () =>
        copyText(JSON.stringify(feature.properties, null, 2)),
      );
      contextAction(
        "copy-wkt",
        "复制 WKT",
        () => copyText(geometryToWkt(feature.geometry!)),
        !feature.geometry,
      );
      contextItems.push({ id: "edit-separator", separator: true });
      contextAction(
        "edit-vertices",
        "编辑顶点",
        () => {
          if (!editing) beginEditing();
          setTool("modify");
        },
        featureBlocked || !canEdit || !feature.geometry,
      );
      contextAction(
        "delete-feature",
        "删除要素…",
        () => {
          if (!editing) beginEditing();
          openModal("delete");
        },
        featureBlocked || !canEdit,
        true,
        !canEdit ? "当前来源只读" : undefined,
      );
    }
  }
  return (
    <ErrorContext.Provider value={t(error)}>
      <div
        className="app"
        onContextMenu={(event) => {
          const target = event.target as Element;
          if (nativeTextTarget(target) || target.closest(".app-header")) return;
          const textTarget = target.closest(
            "pre, code, .inline-error, .warning, .error-banner, .form-note",
          );
          if (!textTarget?.textContent?.trim()) return;
          event.preventDefault();
          setContext({
            kind: "text",
            text: textTarget.textContent,
            anchor: {
              x: event.clientX,
              y: event.clientY,
              returnFocus: document.activeElement as HTMLElement,
            },
          });
        }}
      >
        {context && (
          <ContextMenu
            anchor={context.anchor}
            label={
              context.kind === "map"
                ? t("地图操作")
                : context.kind === "record"
                  ? t("要素操作")
                  : context.kind === "field"
                    ? t("字段操作")
                    : t("文本操作")
            }
            items={contextItems}
            onClose={() => setContext(undefined)}
          />
        )}
        {commandOpen && (
          <Suspense fallback={null}>
            <CommandPalette commands={uiCommands} onClose={() => setCommandOpen(false)} />
          </Suspense>
        )}
        <header
          className="app-header"
          onMouseDown={(event) => {
            if (!desktop || event.button !== 0 || event.detail === 2) return;
            if (
              (event.target as Element).closest(
                "button, summary, .header-menu, .header-actions, .window-controls",
              )
            )
              return;
            event.preventDefault();
            void getCurrentWindow()
              .startDragging()
              .catch((reason) => setError(errorText(reason)));
          }}
          onDoubleClick={(event) => {
            if (
              !desktop ||
              (event.target as Element).closest(
                "button, summary, .header-menu, .header-actions, .window-controls",
              )
            )
              return;
            void getCurrentWindow()
              .toggleMaximize()
              .catch((reason) => setError(errorText(reason)));
          }}
        >
          <img className="brand-mark" src={brandMarkUrl} alt="zGIS" />
          <nav
            className="header-menus"
            aria-label={t("主菜单")}
            hidden={modal === "settings"}
          >
            <HeaderMenu label={t("文件")}>
              <button onClick={() => requestNewLayer()} disabled={busy}>
                <Plus />{t("新建")}</button>
              <button onClick={openFiles} disabled={busy}>
                <FolderOpen />{t("打开")}</button>
              {desktop && <button onClick={openGdb} disabled={busy}>
                <FolderOpen />{t("打开 GDB…")}</button>}
              <button
                onClick={() => void save(true)}
                disabled={!active || busy || Boolean(active.db) || isGdbLayer(active)}
              >
                <Save />{t("另存为")}</button>
              <hr />
              <button
                disabled={!active || busy}
                onClick={() => openModal("export")}
              >
                <Download />{t("导出为")}</button>
            </HeaderMenu>
            <HeaderMenu label={t("数据")}>
              <button
                onClick={() => {
                  insertionGroup.current = undefined;
                  requestSources("mysql");
                }}
                disabled={!desktop || busy}
              >
                <Database />{t("Mysql 数据源")}</button>
              <button onClick={openSources} disabled={!desktop || busy}>
                <Database />{t("PostGIS 数据源")}</button>
            </HeaderMenu>
            <button
              ref={toolboxTrigger}
              className="quiet"
              aria-label={t("工具")}
              aria-pressed={toolboxOpen}
              disabled={busy}
              onClick={toggleToolbox}
            >{t("工具")}</button>
            <button
              className="quiet"
              id="settings-trigger" aria-label={t("设置")}
              aria-pressed={modal === "settings"}
              disabled={busy || !configReady}
              onClick={() => {
                setSettingCategory("appearance");
                openModal("settings");
              }}
            >{t("设置")}</button>
          </nav>
          <div
            className="document-title"
            title={active?.displayName ?? active?.name}
          >
            {active?.displayName ?? active?.name ?? ""}
            {active && (
              <span
                className={`document-state ${active.dirty ? "document-state-dirty" : ""}`}
                title={t(sourceSaveState)}
              >
                {t(sourceSaveState)}
              </span>
            )}
          </div>
          <div className="header-actions">
            {desktop && modal !== "settings" && (
              <>
                <IconButton
                  label="Agent"
                  active={agentOpen}
                  disabled={busy}
                  onClick={() => {
                    setInspector(undefined);
                    setStylePreview(undefined);
                    setToolboxOpen(false);
                    setAgentMounted(true);
                    setAgentOpen((v) => !v);
                  }}
                >
                  <Bot />
                </IconButton>
              </>
            )}
          </div>
          {desktop && !isMacOS && (
            <div className="window-controls">
              <IconButton
                label={t("最小化")}
                onClick={() =>
                  void getCurrentWindow()
                    .minimize()
                    .catch((reason) => setError(errorText(reason)))
                }
              >
                <Minus />
              </IconButton>
              <IconButton
                label={windowMaximized ? t("还原窗口") : t("最大化")}
                onClick={() =>
                  void getCurrentWindow()
                    .toggleMaximize()
                    .catch((reason) => setError(errorText(reason)))
                }
              >
                {windowMaximized ? <Copy /> : <Square />}
              </IconButton>
              <IconButton
                label={t("关闭窗口")}
                disabled={busy || !recoveryReady}
                onClick={() => void requestExit()}
              >
                <X />
              </IconButton>
            </div>
          )}
        </header>
        <input
          ref={input}
          type="file"
          multiple
          accept=".json,.geojson,.csv,.shp,.dbf,.prj,.cpg,.shx,.zip"
          hidden
          onChange={async (e) => {
            const list = Array.from(e.target.files ?? []);
            if (
              list.some((f) => f.size > MAX_FILE_BYTES) ||
              list.reduce((n, f) => n + f.size, 0) > MAX_FILE_BYTES
            ) {
              setError(`单次导入文件总大小不能超过 ${MAX_FILE_BYTES / 1024 / 1024} MB。`);
              e.target.value = "";
              return;
            }
            const files: InputFile[] = [];
            for (const file of list) {
              files.push({
                name: file.name,
                bytes: new Uint8Array(await file.arrayBuffer()),
              });
            }
            await acceptFiles(files);
            e.target.value = "";
          }}
        />
        {desktop && pendingL3.length > 0 && (
          <L3ConfirmBar actions={pendingL3} onDecide={handleL3Decide} />
        )}
        <main
          hidden={
            modal === "settings" ||
            modal === "postgis-manager" ||
            modal === "mysql-manager"
          }
          className="workspace"
          ref={workspaceElement}
          style={
            {
              "--layer-panel-width": `${shownLayerPanelWidth}px`,
              "--right-sidebar-width": `${shownSidebarWidth}px`,
            } as CSSProperties
          }
          data-layers={layersOpen}
          data-sidebar={rightSidebarOpen}
        >
          <aside className="layers-panel" hidden={!layersOpen}>
            <div
              className="layer-panel-resizer"
              role="separator"
              aria-label={t("调整图层栏宽度")}
              aria-orientation="vertical"
              aria-valuenow={shownLayerPanelWidth}
              aria-valuemin={200}
              aria-valuemax={layerPanelMaxWidth}
              tabIndex={0}
              onKeyDown={(e) => {
                if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key))
                  return;
                e.preventDefault();
                setLayerPanelWidth(
                  e.key === "Home"
                    ? 200
                    : e.key === "End"
                      ? layerPanelMaxWidth
                      : Math.max(
                          200,
                          Math.min(
                            layerPanelMaxWidth,
                            shownLayerPanelWidth +
                              (e.key === "ArrowRight" ? 20 : -20),
                          ),
                        ),
                );
              }}
              onPointerDown={(e) => {
                if (e.button === 0) {
                  e.preventDefault();
                  e.currentTarget.setPointerCapture(e.pointerId);
                }
              }}
              onPointerMove={(e) => {
                if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
                const left =
                  workspaceElement.current?.getBoundingClientRect().left ?? 0;
                setLayerPanelWidth(
                  Math.max(
                    200,
                    Math.min(layerPanelMaxWidth, Math.round(e.clientX - left)),
                  ),
                );
              }}
              onPointerUp={(e) => {
                if (e.currentTarget.hasPointerCapture(e.pointerId))
                  e.currentTarget.releasePointerCapture(e.pointerId);
              }}
            />

            <LayerTree
              tree={reconcileTree(
                tree,
                layers.map((l) => l.id),
              )}
              layers={layers}
              activeId={activeId}
              busy={busy || Boolean(cellDraft)}
              desktop={desktop}
              readonlyIds={layers
                .filter(
                  (l) =>
                    isGdbLayer(l) || (Boolean(l.db) &&
                    (!l.db?.keyColumns.length || uncertainDocs.has(l.id))),
                )
                .map((l) => l.id)}
              onSelect={(id) => {
                if (cellDraft) return;
                if (!activateLayer(id)) return;
              }}
              onProperties={(id) => {
                if (cellDraft || busy) return;
                if (!layers.some((l) => l.id === id)) return;
                if (!activateLayer(id)) return;
                openModal("layer");
              }}
              onStyle={(id) => openInspector(id)}
              onAliasLayer={(id, value) => {
                const displayName = value.trim();
                if (
                  cellDraft ||
                  busy ||
                  !displayName ||
                  displayName.length > 120
                )
                  return;
                setLayers((old) =>
                  old.map((l) =>
                    l.id === id
                      ? {
                          ...l,
                          displayName:
                            displayName === l.name ? undefined : displayName,
                        }
                      : l,
                  ),
                );
                setStatus("图层别名已设置");
              }}
              onRenameLayer={(id, name) => {
                const layer = layers.find((l) => l.id === id);
                if (!layer?.sourceId || busy || cellDraft || isGdbLayer(layer)) return;
                void task(async () => {
                  const renamed = await api.renameSourceFile(
                    layer.sourceId!,
                    name,
                  );
                  const next = currentLayers.current.map((l) =>
                    l.sourceId === layer.sourceId
                      ? {
                          ...l,
                          name: renamed.name,
                          sourcePath: renamed.path,
                          sourceHash: renamed.sourceHash,
                        }
                      : l,
                  );
                  setLayers(next);
                  currentLayers.current = next;
                  if (desktop) await writeSnapshot(next);
                  setStatus("文件已重命名");
                });
              }}
              onNewFile={(group) => requestNewLayer(group)}
              onDeleteGroup={(id) => {
                if (busy || cellDraft) return;
                const ids = new Set(treeGroupLayerIds(tree, id));
                if (editingLayerId && ids.has(editingLayerId)) {
                  setError("请先保存并退出分组内图层编辑，再删除分组");
                  return;
                }
                void task(async () => {
                  dismissPublicationLayers(ids);
                  const next = currentLayers.current.filter(
                    (l) => !ids.has(l.id),
                  );
                  setTree((old) => deleteTreeGroup(old, id));
                  setLayers(next);
                  currentLayers.current = next;
                  for (const layerId of ids) {
                    histories.current.delete(layerId);
                    dbBaselines.current.delete(layerId);
                    dbBounds.current.delete(layerId);
                    dbReadLimits.current.delete(layerId);
                  }
                  if (activeId && ids.has(activeId)) setActiveId(next[0]?.id);
                });
              }}
              onFit={(id) => {
                if (cellDraft) return;
                if (!activateLayer(id)) return;
                setFitNonce((n) => n + 1);
              }}
              onToggleLayer={(id) =>
                setLayers((old) =>
                  old.map((l) =>
                    l.id === id ? { ...l, visible: !l.visible } : l,
                  ),
                )
              }
              onToggleGroup={(id) =>
                setTree((old) => {
                  const visit = (nodes: LayerTreeNode[]): LayerTreeNode[] =>
                    nodes.map((n) =>
                      n.kind === "group"
                        ? {
                            ...n,
                            visible: n.id === id ? !n.visible : n.visible,
                            children: visit(n.children),
                          }
                        : n,
                    );
                  return visit(old);
                })
              }
              onCollapseGroup={(id) =>
                setTree((old) => {
                  const visit = (nodes: LayerTreeNode[]): LayerTreeNode[] =>
                    nodes.map((n) =>
                      n.kind === "group"
                        ? {
                            ...n,
                            collapsed: n.id === id ? !n.collapsed : n.collapsed,
                            children: visit(n.children),
                          }
                        : n,
                    );
                  return visit(old);
                })
              }
              onMove={(id, target, position) => {
                try {
                  setTree((old) => {
                    try {
                      return moveTreeNode(old, id, target, position);
                    } catch {
                      return old;
                    }
                  });
                } catch (reason) {
                  setError(errorText(reason));
                }
              }}
              onAddFiles={(group) => {
                insertionGroup.current = group;
                requestFiles();
              }}
              onAddMysql={(group) => {
                insertionGroup.current = group;
                requestSources("mysql");
              }}
              hasMysqlSources={mysqlSourceCount > 0}
              hasPostgisSources={postgisSourceCount > 0}
              onAddPostgis={(group) => {
                insertionGroup.current = group;
                requestSources();
              }}
              onNewGroup={(name, parent) =>
                setTree((old) =>
                  addTreeGroup(
                    old,
                    {
                      kind: "group",
                      id: crypto.randomUUID(),
                      name,
                      visible: true,
                      collapsed: false,
                      children: [],
                    },
                    parent,
                  ),
                )
              }
              onRenameGroup={(id, name) =>
                setTree((old) => updateTreeGroup(old, id, { name }))
              }
              onOpenTable={(id) => {
                if (busy || cellDraft) return;
                if (!activateLayer(id)) return;
                setTableOpen(true);
                setTableMaximized(false);
              }}
              removalBusy={busy}
              onRemoveLayer={(id) => {
                if (busy) return;
                const layer = layers.find((item) => item.id === id);
                if (!layer) return;
                setError("");
                if (
                  layer.dirty ||
                  editingLayerId === id ||
                  cellDraft?.layerId === id
                ) {
                  setClosingLayerId(id);
                  setModal("close");
                } else void closeLayer(id);
              }}
              onDissolveGroup={(id) => {
                if (busy || cellDraft) return;
                setTree((old) => dissolveTreeGroup(old, id));
              }}
            />
          </aside>
          <section className="map-column">
            <div className="map-container">
              <div
                className="map-toolbar"
                role="toolbar"
                aria-orientation="vertical"
                aria-label={t("地图工具")}
              >
                <div className="tool-group" role="group" aria-label={t("浏览")}>
                  {tools
                    .filter(
                      (item) => item.value === "pan" || item.value === "select",
                    )
                    .map(renderMapTool)}
                </div>
                <span className="toolbar-separator" role="separator" />
                <div className="tool-group" role="group" aria-label={t("编辑会话")}>
                  <IconButton
                    label={editing ? t("退出编辑") : t("编辑")}
                    className="edit-toggle"
                    active={editing}
                    disabled={!canEdit || busy || gestureActive}
                    onClick={() =>
                      editing ? requestFinishEditing() : beginEditing()
                    }
                  >
                    {editing ? <LogOut /> : <Pencil />}
                  </IconButton>
                </div>
                {editing && (
                  <>
                    <span className="toolbar-separator" role="separator" />
                    <div
                      className="tool-group"
                      role="group"
                      aria-label={t("新增要素")}
                    >
                      {tools
                        .filter(
                          (item) =>
                            item.value === "Point" ||
                            item.value === "LineString" ||
                            item.value === "Polygon",
                        )
                        .map(renderMapTool)}
                      {sketching && (
                        <div className="editing-tools">
                          {sketching && (
                            <IconButton
                              label={t("完成绘制")}
                              disabled={
                                nodeCount <
                                (tool === "Polygon"
                                  ? 3
                                  : tool === "LineString"
                                    ? 2
                                    : 1)
                              }
                              onClick={() => setFinishNonce((n) => n + 1)}
                            >
                              <Check />
                            </IconButton>
                          )}
                          <IconButton
                            label={
                              sketching
                                ? t("取消绘制")
                                : tool === "modify"
                                  ? t("结束顶点编辑")
                                  : t("结束移动")
                            }
                            onClick={() => {
                              if (sketching) cancelDrawing();
                              else setTool("select");
                            }}
                          >
                            <X />
                          </IconButton>
                        </div>
                      )}
                    </div>
                    <span className="toolbar-separator" role="separator" />
                    <div
                      className="tool-group"
                      role="group"
                      aria-label={t("几何编辑")}
                    >
                      {tools
                        .filter(
                          (item) =>
                            item.value === "modify" || item.value === "move",
                        )
                        .map(renderMapTool)}
                      <IconButton
                        label={t("捕捉当前图层顶点和边")}
                        active={snapping}
                        disabled={!editable || busy}
                        onClick={() => setSnapping((v) => !v)}
                      >
                        <Magnet />
                      </IconButton>
                      {(tool === "modify" || tool === "move") && (
                        <div className="editing-tools">
                          <IconButton
                            label={
                              tool === "modify" ? t("结束顶点编辑") : t("结束移动")
                            }
                            onClick={() => setTool("select")}
                          >
                            <X />
                          </IconButton>
                        </div>
                      )}
                    </div>
                    <span className="toolbar-separator" role="separator" />
                    <div className="tool-group" role="group" aria-label={t("历史")}>
                      <IconButton
                        label={t("撤销")}
                        disabled={
                          !h?.past.length ||
                          Boolean(drawDraft) ||
                          gestureActive ||
                          !editable ||
                          busy ||
                          Boolean(cellDraft)
                        }
                        onClick={() => history("undo")}
                      >
                        <Undo2 />
                      </IconButton>
                      <IconButton
                        label={t("重做")}
                        disabled={
                          !h?.future.length ||
                          Boolean(drawDraft) ||
                          gestureActive ||
                          !editable ||
                          busy ||
                          Boolean(cellDraft)
                        }
                        onClick={() => history("redo")}
                      >
                        <Redo2 />
                      </IconButton>
                    </div>
                    <span className="toolbar-separator" role="separator" />
                    <div
                      className="tool-group"
                      role="group"
                      aria-label={t("记录操作")}
                    >
                      <IconButton
                        label={t("删除选中要素")}
                        disabled={
                          !selected ||
                          !editable ||
                          busy ||
                          Boolean(cellDraft) ||
                          Boolean(drawDraft) ||
                          gestureActive
                        }
                        onClick={() => openModal("delete")}
                      >
                        <Trash2 />
                      </IconButton>
                    </div>
                    <span className="toolbar-separator" role="separator" />
                    <div className="tool-group" role="group" aria-label={t("保存")}>
                      <IconButton
                        label={t("保存编辑")}
                        disabled={
                          !canEdit ||
                          !active?.dirty ||
                          busy ||
                          Boolean(cellDraft) ||
                          Boolean(drawDraft) ||
                          gestureActive
                        }
                        onClick={() => void save()}
                      >
                        <Save />
                      </IconButton>
                    </div>
                  </>
                )}
              </div>
              {editing && (
                <div
                  className="map-edit-help"
                  role="status"
                  aria-label={t("矢量编辑提示")}
                >
                  <strong>
                    {active?.displayName ?? active?.name}{t(" · 编辑中")}{sourceSaveState && ` · ${t(sourceSaveState)}`}
                    {selected ? t(" · 已选中 1 个要素") : t(" · 未选中要素")}
                  </strong>
                  <span>
                    {tool === "modify"
                      ? selected
                        ? t("已选中要素 · 拖动顶点修改 · 拖动边增加顶点 · Alt+单击顶点删除")
                        : t("请先单击要素或属性表记录 · 选中后拖动顶点修改 · 拖动边增加顶点")
                      : tool === "move"
                        ? selected
                          ? t("已选中要素 · 直接拖动要素移动 · 拖动空白处平移地图")
                          : t("请先单击要素或属性表记录 · 选中后直接拖动要素移动")
                        : sketching
                          ? tool === "Point"
                            ? t("单击地图新增点 · Esc 返回选择")
                            : t("单击添加节点 · Enter 或双击完成 · Backspace 撤节点 · Esc 取消")
                          : t("选择要素后可移动、编辑顶点或修改属性 · 保存后退出编辑")}
                  </span>
                  {selected && !sketching && (
                    <div className="map-edit-actions">
                      <button
                        className="quiet"
                        onClick={() => openModal("json")}
                      >{t("编辑 JSON 属性")}</button>
                      {selected.geometry && (
                        <button
                          className="quiet"
                          onClick={() => openModal("wkt")}
                        >{t("编辑 WKT 几何")}</button>
                      )}
                    </div>
                  )}
                  {drawDraft && (
                    <button
                      className="quiet"
                      disabled={busy}
                      onClick={() => setUndoNodeNonce((n) => n + 1)}
                    >{t("撤回上一节点")}</button>
                  )}
                </div>
              )}
              <div
                ref={coordsRef}
                className="map-coordinates"
                aria-label={t("经纬度坐标")}
              >
                104.00000, 34.00000
              </div>
              {busy && busyKind && (
                <button
                  disabled={cancelling}
                  className="map-cancel"
                  onClick={async () => {
                    setCancelling(true);
                    if (busyKind === "parse") cancelParsing();
                    else if (analysisJob.current) {
                      try {
                        const accepted = await api.cancelAnalysis(
                          analysisJob.current,
                        );
                        setStatus(
                          accepted
                            ? "已请求取消，等待计算结束…"
                            : "分析已结束或当前任务不可取消，等待结果…",
                        );
                        if (!accepted) setCancelling(false);
                      } catch (reason) {
                        setError(errorText(reason));
                        setCancelling(false);
                      }
                    }
                  }}
                >
                  {cancelling
                    ? t("正在取消…")
                    : busyKind === "analysis"
                      ? t("取消分析")
                      : t("取消解析")}
                </button>
              )}

              <MapView
                onContextMenu={(value) => {
                  const sketching =
                    tool === "Point" ||
                    tool === "LineString" ||
                    tool === "Polygon";
                  if (value.featureId && !busy && !cellDraft && !sketching)
                    selectFeature(value.featureId, true);
                  setContext({
                    kind: "map",
                    anchor: {
                      x: value.x,
                      y: value.y,
                      returnFocus: value.returnFocus,
                    },
                    coordinate: value.coordinate,
                    layerId: activeId,
                    featureId: sketching ? undefined : value.featureId,
                  });
                }}
                disabled={busy || Boolean(cellDraft) || Boolean(modal)}
                editable={editable}
                theme={theme}
                snapping={snapping}
                finishNonce={finishNonce}
                cancelNonce={cancelNonce}
                undoNodeNonce={undoNodeNonce}
                drawDraft={drawDraft}
                onDrawDraft={setDrawDraft}
                onGestureState={setGestureActive}
                featureFitNonce={featureFitNonce}
                analysisFocus={analysisFocus}
                onNodeCount={setNodeCount}
                layers={displayMapLayers}
                activeId={activeId}
                selectedId={selectedId}
                tool={tool}
                services={configReady ? services : []}
                basemap={basemap}
                basemapVisible={configReady && basemapVisible}
                fitNonce={fitNonce}
                viewportCommand={viewportCommand}
                onSelect={(id) => { setAnalysisFocus(undefined); selectFeature(id, true); }}
                onEdit={onGeometry}
                onPosition={updatePosition}
                onBounds={setBounds}
              />
              <BasemapControl
                services={configReady ? services : []}
                value={basemap}
                visible={basemapVisible}
                onChange={setBasemap}
                onVisible={setBasemapVisible}
              />
              <div className="map-fit">
                <IconButton
                  label={t("缩放至图层")}
                  disabled={!active}
                  onClick={() => setFitNonce((n) => n + 1)}
                >
                  <LocateFixed />
                </IconButton>
              </div>
            </div>
            <section
              className={`attribute-panel ${tableOpen ? "" : "collapsed"}`}
              data-maximized={tableMaximized}
              style={{
                height: tableOpen
                  ? tableMaximized
                    ? "100%"
                    : tableHeight
                  : "auto",
              }}
            >
              <div
                className="table-resizer"
                role="separator"
                aria-label={t("调整属性表高度")}
                aria-orientation="horizontal"
                aria-valuenow={tableHeight}
                hidden={!tableOpen || tableMaximized}
                aria-valuemin={140}
                aria-valuemax={600}
                tabIndex={0}
                onKeyDown={(e) => {
                  if (e.key === "ArrowUp" || e.key === "ArrowDown") {
                    e.preventDefault();
                    setTableHeight((h) =>
                      Math.max(
                        140,
                        Math.min(600, h + (e.key === "ArrowUp" ? 20 : -20)),
                      ),
                    );
                  }
                }}
                onPointerDown={(e) => {
                  const target = e.currentTarget;
                  target.setPointerCapture(e.pointerId);
                }}
                onPointerMove={(e) => {
                  if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
                  const bottom =
                    e.currentTarget.parentElement!.getBoundingClientRect()
                      .bottom;
                  const available =
                    e.currentTarget
                      .closest(".map-column")!
                      .getBoundingClientRect().height - 180;
                  setTableHeight(
                    Math.max(140, Math.min(600, available, bottom - e.clientY)),
                  );
                }}
                onPointerUp={(e) =>
                  e.currentTarget.releasePointerCapture(e.pointerId)
                }
              />
              <header>
                <span className="attribute-title">{t("属性表")}{tableOpen && (
                    <>
                      {" "}
                      <span className="count">
                        {active?.features.length ?? 0}
                      </span>
                    </>
                  )}
                </span>
                {tableOpen && (
                  <>
                    <div className="search-field">
                      <Search />
                      <input
                        aria-label={t("搜索属性")}
                        placeholder={t("搜索属性")}
                        value={search}
                        aria-busy={searching}
                        disabled={Boolean(cellDraft)}
                        onChange={(e) => {
                          setSearch(e.target.value);
                          setPage(0);
                        }}
                      />
                    </div>
                    <IconButton
                      label={t("编辑属性")}
                      active={tableEditing}
                      className="edit-toggle"
                      disabled={!canEdit || busy || Boolean(cellDraft)}
                      onClick={() => {
                        if (!editing) {
                          beginEditing();
                          return;
                        }
                        setTableEditing((v) => !v);
                        setTool("select");
                      }}
                    >
                      <Pencil />
                    </IconButton>
                    {tableMaximized && editing && (
                      <>
                        <IconButton
                          label={t("撤销")}
                          disabled={
                            !h?.past.length ||
                            Boolean(drawDraft) ||
                            gestureActive ||
                            !editable ||
                            busy ||
                            Boolean(cellDraft)
                          }
                          onClick={() => history("undo")}
                        >
                          <Undo2 />
                        </IconButton>
                        <IconButton
                          label={t("重做")}
                          disabled={
                            !h?.future.length ||
                            Boolean(drawDraft) ||
                            gestureActive ||
                            !editable ||
                            busy ||
                            Boolean(cellDraft)
                          }
                          onClick={() => history("redo")}
                        >
                          <Redo2 />
                        </IconButton>
                      </>
                    )}
                    <div className="pagination">
                      <IconButton
                        label={t("上一页")}
                        disabled={searching || page === 0 || Boolean(cellDraft)}
                        onClick={() => setPage((n) => n - 1)}
                      >
                        <ChevronLeft />
                      </IconButton>
                      <span>
                        {page + 1} / {totalPages}
                      </span>
                      <IconButton
                        label={t("下一页")}
                        disabled={searching || page + 1 >= totalPages || Boolean(cellDraft)}
                        onClick={() => setPage((n) => n + 1)}
                      >
                        <ChevronRight />
                      </IconButton>
                    </div>
                  </>
                )}
                <div
                  className="attribute-window-controls"
                  role="group"
                  aria-label={t("属性表显示控制")}
                >
                  {tableOpen && (
                    <IconButton
                      label={tableMaximized ? t("还原属性表") : t("最大化属性表")}
                      active={tableMaximized}
                      onClick={() => setTableMaximized((v) => !v)}
                    >
                      {tableMaximized ? <Minimize2 /> : <Maximize2 />}
                    </IconButton>
                  )}
                  <IconButton
                    label={tableOpen ? t("收起属性表") : t("展开属性表")}
                    onClick={() => {
                      setTableOpen((v) => !v);
                      setTableMaximized(false);
                    }}
                    disabled={Boolean(cellDraft)}
                  >
                    {tableOpen ? <ChevronDown /> : <ChevronUp />}
                  </IconButton>
                </div>
              </header>
              {tableOpen && tableEditing && (
                <div className="table-edit-note">
                  {editable
                    ? t("双击单元格或 Enter 编辑 · Enter 应用 · Tab 下一字段 · Esc 取消")
                    : t("当前来源只读")}
                </div>
              )}
              {tableOpen &&
                selected &&
                !filtered.some((f) => f.id === selected.id) && (
                  <div className="table-edit-note">{t("选中要素已被筛选隐藏")}{" "}
                    <button
                      className="quiet"
                      disabled={Boolean(cellDraft)}
                      onClick={() => {
                        setSearch("");
                        setTableLocateNonce((n) => n + 1);
                      }}
                    >{t("显示选中项")}</button>
                  </div>
                )}
              {cellDraft?.error && (
                <div className="cell-error" role="alert">
                  {cellDraft.field}: {t(cellDraft.error)}
                </div>
              )}
              {tableOpen && (
                <div className="table-scroll">
                  <table
                    className={widths ? "resized-columns" : undefined}
                    style={
                      widths
                        ? {
                            width: columnKeys.reduce(
                              (sum, key) => sum + (widths[key] ?? 140),
                              0,
                            ),
                          }
                        : undefined
                    }
                  >
                    {widths && (
                      <colgroup>
                        {columnKeys.map((key) => (
                          <col
                            key={key}
                            style={{ width: widths[key] ?? 140 }}
                          />
                        ))}
                      </colgroup>
                    )}
                    <thead>
                      <tr>
                        <th className="index-cell">
                          #{renderColumnResizer("index", t("序号"))}
                        </th>
                        <th>{t("几何")}{" "}
                          <button
                            className="quiet field-add"
                            aria-label={t("添加字段")}
                            disabled={!active || !editable || busy}
                            onClick={() => openModal("field")}
                          >
                            <Plus />
                          </button>
                          {renderColumnResizer("geometry", t("几何"))}
                        </th>
                        {displayFields.map((field) => (
                          <th
                            key={field}
                            title={field}
                            aria-label={field}
                            draggable={!cellDraft}
                            onDragStart={(e) => {
                              if (
                                (e.target as HTMLElement).closest(
                                  ".column-resizer",
                                )
                              ) {
                                e.preventDefault();
                                return;
                              }
                              columnDrag.current = field;
                              e.dataTransfer.setData("text/plain", field);
                              e.dataTransfer.effectAllowed = "move";
                            }}
                            onDragEnd={() => {
                              columnDrag.current = null;
                            }}
                            onDragOver={(e) => {
                              if (!columnDrag.current) return;
                              e.preventDefault();
                              e.dataTransfer.dropEffect = "move";
                            }}
                            onDrop={(e) => {
                              const from = columnDrag.current;
                              if (!from || !activeId || from === field) return;
                              e.preventDefault();
                              e.stopPropagation();
                              const next = displayFields.filter(
                                (name) => name !== from,
                              );
                              const rect =
                                e.currentTarget.getBoundingClientRect();
                              next.splice(
                                next.indexOf(field) +
                                  (e.clientX > rect.left + rect.width / 2
                                    ? 1
                                    : 0),
                                0,
                                from,
                              );
                              setColumnOrders((old) => ({
                                ...old,
                                [activeId]: next,
                              }));
                              columnDrag.current = null;
                            }}
                            onContextMenu={(event) => {
                              event.preventDefault();
                              event.stopPropagation();
                              event.currentTarget
                                .querySelector("details")
                                ?.removeAttribute("open");
                              if (active)
                                setContext({
                                  kind: "field",
                                  layerId: active.id,
                                  field,
                                  anchor: {
                                    x: event.clientX,
                                    y: event.clientY,
                                    returnFocus:
                                      event.currentTarget.querySelector(
                                        "summary",
                                      ),
                                  },
                                });
                            }}
                            onKeyDown={(event) => {
                              if (
                                event.altKey &&
                                !cellDraft &&
                                activeId &&
                                (event.key === "ArrowLeft" ||
                                  event.key === "ArrowRight")
                              ) {
                                event.preventDefault();
                                event.stopPropagation();
                                const next = [...displayFields];
                                const from = next.indexOf(field);
                                const to =
                                  from + (event.key === "ArrowLeft" ? -1 : 1);
                                if (to >= 0 && to < next.length) {
                                  [next[from], next[to]] = [
                                    next[to],
                                    next[from],
                                  ];
                                  setColumnOrders((old) => ({
                                    ...old,
                                    [activeId]: next,
                                  }));
                                }
                                return;
                              }
                              if (!(
                                event.key === "ContextMenu" ||
                                (event.shiftKey && event.key === "F10")
                              ))
                                return;
                              event.preventDefault();
                              event.stopPropagation();
                              event.currentTarget
                                .querySelector("details")
                                ?.removeAttribute("open");
                              const rect =
                                event.currentTarget.getBoundingClientRect();
                              if (active)
                                setContext({
                                  kind: "field",
                                  layerId: active.id,
                                  field,
                                  anchor: {
                                    x: rect.left,
                                    y: rect.bottom,
                                    returnFocus:
                                      event.currentTarget.querySelector(
                                        "summary",
                                      ),
                                  },
                                });
                            }}
                          >
                            <HeaderMenu label={field}>
                              <span className="field-info">
                                {t(fieldSummary(field))}
                              </span>
                              <button
                                disabled={!editable || busy}
                                onClick={() => openModal("field")}
                              >
                                <Plus />{t("添加字段")}</button>
                              <button
                                disabled={!editable || busy}
                                onClick={() => {
                                  setFieldTarget(field);
                                  setNewField(field);
                                  openModal("rename-field");
                                }}
                              >{t("重命名字段")}</button>
                              <button
                                disabled={!editable || busy}
                                onClick={() => {
                                  setFieldTarget(field);
                                  openModal("delete-field");
                                }}
                              >{t("删除字段")}</button>
                            </HeaderMenu>
                            {renderColumnResizer(`field:${field}`, field)}
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody>
                      {shown.map((f, index) => (
                        <tr
                          key={f.id}
                          ref={selectedId === f.id ? selectedRow : undefined}
                          aria-selected={selectedId === f.id}
                          className={selectedId === f.id ? "selected" : ""}
                          tabIndex={
                            selectedId === f.id || (!selectedId && index === 0)
                              ? 0
                              : -1
                          }
                          onContextMenu={(event) => {
                            if (nativeTextTarget(event.target as Element))
                              return;
                            event.preventDefault();
                            event.stopPropagation();
                            openRecordContext(
                              {
                                x: event.clientX,
                                y: event.clientY,
                                returnFocus: event.currentTarget,
                              },
                              f,
                              (event.target as Element).closest<HTMLElement>(
                                "td[data-field]",
                              )?.dataset.field,
                            );
                          }}
                          onKeyDown={(event) => {
                            if (
                              nativeTextTarget(event.target as Element) ||
                              !(
                                event.key === "ContextMenu" ||
                                (event.shiftKey && event.key === "F10")
                              )
                            )
                              return;
                            event.preventDefault();
                            event.stopPropagation();
                            const target = event.target as HTMLElement;
                            const rect = target.getBoundingClientRect();
                            openRecordContext(
                              {
                                x: rect.left,
                                y: rect.bottom,
                                returnFocus: target,
                              },
                              f,
                              target.closest<HTMLElement>("td[data-field]")
                                ?.dataset.field,
                            );
                          }}
                          onClick={() => {
                            if (leaveCell({ featureId: f.id }))
                              selectFeature(f.id);
                          }}
                          onDoubleClick={() => {
                            if (cellDraft || tableEditing) return;
                            selectFeature(f.id);
                            centerImmediately.current = true;
                            setTableLocateNonce((n) => n + 1);
                            setFeatureFitNonce((n) => n + 1);
                          }}
                        >
                          <td className="index-cell">
                            {effectivePage * pageSize + index + 1}
                          </td>
                          <td>{f.geometry?.type ?? t("空")}</td>
                          {displayFields.map((field) => {
                            const draft =
                              cellDraft?.featureId === f.id &&
                              cellDraft.layerId === activeId &&
                              cellDraft.field === field
                                ? cellDraft
                                : null;
                            const value = f.properties[field];
                            const cellDisplay =
                              value === null ? "NULL" : stringify(value);
                            return (
                              <td
                                key={field}
                                title={draft ? undefined : cellDisplay}
                                className={
                                  draft
                                    ? "attribute-cell editing"
                                    : "attribute-cell"
                                }
                                data-feature={f.id}
                                data-field={field}
                                tabIndex={
                                  tableEditing && editable ? 0 : undefined
                                }
                                onClick={(e) => {
                                  e.stopPropagation();
                                  if (leaveCell({ featureId: f.id, field }))
                                    selectFeature(f.id);
                                }}
                                onDoubleClick={(e) => {
                                  if (!tableEditing) return;
                                  e.stopPropagation();
                                  beginCell(f, field);
                                }}
                                onKeyDown={(e) => {
                                  if (
                                    e.target !== e.currentTarget ||
                                    e.key !== "Enter"
                                  )
                                    return;
                                  e.preventDefault();
                                  beginCell(f, field);
                                }}
                              >
                                {draft ? (
                                  <>
                                    <span
                                      className="cell-size-reference"
                                      aria-hidden="true"
                                    >
                                      {cellDisplay || "\u00a0"}
                                    </span>
                                    {renderCellInput()}
                                  </>
                                ) : value === null ? (
                                  <span className="null-value">NULL</span>
                                ) : (
                                  cellDisplay
                                )}
                              </td>
                            );
                          })}
                        </tr>
                      ))}
                    </tbody>
                  </table>
                  {!shown.length && (
                    <div className="table-empty">
                      {searching ? t("正在搜索…") : active ? t("没有匹配记录") : t("未载入图层")}
                    </div>
                  )}
                </div>
              )}
            </section>
          </section>
          {(toolboxMounted || inspectorLayer || (agentMounted && desktop)) && (
            <RightSidebar
              hidden={!rightSidebarOpen}
              label={inspectorLayer ? t("图层检查器") : toolboxOpen ? t("工具") : "Agent"}
              width={shownSidebarWidth}
              maxWidth={sidebarMaxWidth}
              onWidthChange={setSidebarWidth}
            >
              <Suspense fallback={null}>
              {inspectorLayer && inspector && <LayerInspector key={inspector.nonce}
                layer={inspectorLayer}
                disabled={busy || Boolean(cellDraft) || gestureActive}
                onPreview={setStylePreview}
                onApply={patch => { setLayers(old => old.map(layer => layer.id === inspector.layerId ? { ...layer, ...patch } : layer)); setStylePreview(undefined); setStatus("图层样式已更新"); }}
                onClose={() => { setInspector(undefined); setStylePreview(undefined); }} />}
              {toolboxMounted && (
                <div className="processing-toolbox-host" hidden={!toolboxOpen}>
                  <ProcessingToolbox
                    requestedTool={requestedTool}
                    layers={layers}
                    activeLayerId={activeId}
                    selectedFeatureId={selectedId}
                    editing={Boolean(editingLayerId)}
                    blockedReason={
                      !desktop
                        ? t("空间分析需要桌面版，请在 zGIS 应用中运行")
                        : modal ||
                            gestureActive ||
                            !recoveryReady ||
                            (busy && !toolboxRunning)
                          ? t("请先完成当前操作")
                          : undefined
                    }
                    onRun={runToolboxAnalysis}
                    onLocateIssue={(focus) => {
                      setAnalysisFocus(focus);
                      if (focus) {
                        activateLayer(focus.layerId);
                        setSelectedId(focus.featureIds[0]);
                        setTableOpen(true);
                      }
                    }}
                    onRunningChange={setToolboxRunning}
                    onClose={() => {
                      if (busyRef.current) return;
                      setToolboxOpen(false);
                      toolboxTrigger.current?.focus();
                    }}
                    onLocateResult={(id) => {
                      if (busyRef.current || editingLayerId) return;
                      if (
                        !currentLayers.current.some((layer) => layer.id === id)
                      ) {
                        setError("结果图层已移除");
                        return;
                      }
                      activateLayer(id);
                      setFitNonce((n) => n + 1);
                    }}
                  />
                </div>
              )}
              {agentMounted && desktop && (
                <div className="processing-toolbox-host" hidden={!agentOpen}>
                  <AgentPanel
                    onClose={() => setAgentOpen(false)}
                    contextSnapshot={agentContextSnapshot}
                    aiTimeline={aiTimeline}
                    pendingL3Count={pendingL3.length}
                    onUndoAiEntry={handleUndoAiEntry}
                    onClearAiTimeline={handleClearAiTimeline}
                  />
                </div>
              )}
              </Suspense>
            </RightSidebar>
          )}
        </main>
        {activeDatabaseConflicts && !modal && (
          <div className="error-banner" role="status">{t("原表与本地编辑存在 ")}{activeDatabaseConflicts.records.length}{t(" 条冲突")}<button
              disabled={busy || Boolean(cellDraft) || Boolean(drawDraft)}
              onClick={() => {
                setConflictChoices({});
                openModal("db-conflicts");
              }}
            >{t("处理同步冲突")}</button>
          </div>
        )}
        {error && !modal && (
          <div className="error-banner" role="alert">
            <span>{t(error)}</span>
            <IconButton label={t("关闭错误")} onClick={() => setError("")}>
              <X />
            </IconButton>
          </div>
        )}
        <div className="operation-status sr-only" role="status">
          {t(status)}
        </div>
        {modal === "db-conflicts" && active && activeDatabaseConflicts && (
          <Modal
            title={t("数据库同步冲突")}
            onClose={() => {
              if (!busy) openModal(null);
            }}
          >
            <p className="form-note">{t("逐条选择保留的版本。同步会保存当前图层的编辑到原表；未选择时保留草稿。")}</p>
            <div className="database-conflict-list">
              {activeDatabaseConflicts.records.map((record, index) => (
                <section className="database-conflict-record" key={record.key}>
                  <h3>{t("记录 ")}{index + 1}</h3>
                  <div className="database-conflict-versions">
                    {[
                      { id: "local", label: "本地版本", feature: record.local },
                      { id: "remote", label: "数据库版本", feature: record.remote },
                    ].map((version) => (
                      <div key={version.id}>
                        <strong>{t(version.label)}</strong>
                        {version.feature ? (
                          <>
                            <pre>
                              {JSON.stringify(
                                version.feature.properties,
                                null,
                                2,
                              )}
                            </pre>
                            <pre>
                              {version.feature.geometry
                                ? geometryToWkt(version.feature.geometry)
                                : t("无几何")}
                            </pre>
                          </>
                        ) : (
                          <p>{t("记录已删除")}</p>
                        )}
                      </div>
                    ))}
                  </div>
                  <label>{t("保留版本")}<select
                      aria-label={t(`冲突版本 ${index + 1}`)}
                      disabled={busy}
                      value={conflictChoices[record.key] ?? ""}
                      onChange={(event) =>
                        setConflictChoices((old) => ({
                          ...old,
                          [record.key]: event.target.value as
                            "local" | "remote",
                        }))
                      }
                    >
                      <option value="" disabled>{t("请选择保留的版本")}</option>
                      <option value="local">{t("保留本地版本")}</option>
                      <option value="remote">{t("保留数据库版本")}</option>
                    </select>
                  </label>
                </section>
              ))}
            </div>
            <div className="modal-actions">
              <button disabled={busy} onClick={() => openModal(null)}>{t("暂不处理")}</button>
              <button
                disabled={
                  busy ||
                  activeDatabaseConflicts.records.some(
                    (record) => !conflictChoices[record.key],
                  )
                }
                onClick={() => void applyDatabaseConflictChoices()}
              >{t("同步所选版本")}</button>
            </div>
          </Modal>
        )}
        {modal === "gdb" && desktop && <Modal title={t("GDB 只读导入")} showError={false} onClose={() => openModal(null)}>
          <Suspense fallback={null}>
            <GdbPanel
              adapter={api}
              onBusy={value => { busyRef.current = value; setBusy(value); }}
              onClose={() => openModal(null)}
              onImport={layer => { addLayers([layer]); setLayersOpen(true); setModal(null); }}
            />
          </Suspense>
        </Modal>}
        {modal === "import" && (
          <Modal
            title={
              pendingFiles.some((file) => /\.csv$/i.test(file.name))
                ? t("CSV 导入")
                : t("文件导入")
            }
            showError={false}
            onClose={() => {
              if (!busy) {
                setPendingFiles([]);
                openModal(null);
              }
            }}
          >
            <ImportPanel
              files={pendingFiles}
              busy={busy}
              error={t(error)}
              onImport={(options) =>
                void importSelected(pendingFiles, {}, options)
              }
              onClose={() => {
                setPendingFiles([]);
                openModal(null);
              }}
              onChange={() => setError("")}
            />
          </Modal>
        )}
        {modal === "export" && active && (
          <Modal
            title={
              exportSaveLayerId.current === active.id ? t("保存图层") : t("导出为")
            }
            showError={false}
            onClose={() => {
              if (!busy) openModal(null);
            }}
          >
            <ExportPanel
              saving={exportSaveLayerId.current === active.id}
              layer={active}
              mode={exportMode}
              crs={exportCrs}
              filename={exportFilename}
              connected={Boolean(connectionId)}
              schema={targetSchema}
              table={targetTable}
              desktop={desktop}
              busy={busy}
              error={t(error)}
              onMode={(value) => {
                setExportMode(value);
                setExportFilename((name) =>
                  name.replace(
                    /\.(geojson|json|csv|shp|zip)$/i,
                    value === "shp"
                      ? exportSaveLayerId.current === active.id
                        ? ".shp"
                        : ".zip"
                      : value === "geojson"
                        ? ".geojson"
                        : ".csv",
                  ),
                );
                setError("");
              }}
              onCrs={setExportCrs}
              onFilename={setExportFilename}
              onSchema={setTargetSchema}
              onTable={setTargetTable}
              onExport={() =>
                void (exportSaveLayerId.current === active.id
                  ? saveWorkspaceLayer()
                  : doExport())
              }
              onClose={() => openModal(null)}
            />
          </Modal>
        )}
        <Suspense fallback={null}>
        {(postgisManagerMounted || modal === "postgis-manager") && (
        <PostgisManager
          open={modal === "postgis-manager"}
          onSourcesChange={setPostgisSourceCount}
          onClose={() => openModal(null)}
          inUseSourceIds={layers.flatMap((layer) =>
            layer.db?.engine !== "mysql" && layer.db?.sourceId
              ? [layer.db.sourceId]
              : [],
          )}
          inUseConnectionIds={layers.flatMap((l) =>
            l.db ? [l.db.connectionId] : [],
          )}
          onActive={(id, config, sourceId) => {
            registerDatabaseConnection("postgis", id, sourceId);
            setConnectionId(id);
            setConnection(config);
          }}
          onLoad={(id, config, layer, sourceId) => {
            registerDatabaseConnection("postgis", id, sourceId);
            if (editingLayerId || cellDraft) {
              setError("请先保存并退出当前图层编辑，再加载数据源");
              return;
            }
            setDbEngine("postgis");
            setConnectionId(id);
            setConnection(config);
            setDbLayers([layer]);
            setDbIndex(0);
            setDbWktColumn("");
            setDbSrid(layer.srid || 4326);
            openModal("db-load");
          }}
        />
        )}
        {(mysqlManagerMounted || modal === "mysql-manager") && (
        <PostgisManager
          engine="mysql"
          onSourcesChange={setMysqlSourceCount}
          open={modal === "mysql-manager"}
          onClose={() => openModal(null)}
          inUseSourceIds={layers.flatMap((layer) =>
            layer.db?.engine === "mysql" && layer.db.sourceId
              ? [layer.db.sourceId]
              : [],
          )}
          inUseConnectionIds={layers.flatMap((l) =>
            l.db ? [l.db.connectionId] : [],
          )}
          onActive={(id, _config, sourceId) =>
            registerDatabaseConnection("mysql", id, sourceId)
          }
          onLoad={(id, config, layer, sourceId) => {
            registerDatabaseConnection("mysql", id, sourceId);
            if (editingLayerId || cellDraft) {
              setError("请先保存并退出当前图层编辑，再加载数据源");
              return;
            }
            setDbEngine("mysql");
            setConnectionId(id);
            setConnection(config);
            setDbLayers([{ ...layer, engine: "mysql" }]);
            setDbIndex(0);
            setDbWktColumn("");
            setDbSrid(layer.srid || 4326);
            setDbLimit(Math.min(dbLimit, 100000));
            setDbUseViewport(false);
            openModal("db-load");
          }}
        />
        )}
        {modal === "settings" && (
          <SettingsPage
            services={services}
            onServices={changeServices}
            category={settingCategory}
            onCategory={setSettingCategory}
            theme={theme}
            onTheme={setTheme}
            error={t(error)}
            onClose={() => openModal(null)}
            onInstallUpdate={(version) => void requestExit(version)}
          />
        )}
        </Suspense>
        {modal === "layer" && active && (
          <Modal
            title={t(`图层属性：${active.displayName ?? active.name}`)}
            onClose={() => openModal(null)}
          >
            <div className="layer-details">
              <h3>{active.displayName ?? active.name}</h3>
              <span className="count">
                {active.features.length.toLocaleString()}{t(" 个要素")}</span>
              <details open>
                <summary>{t("属性字段 · ")}{fields.length}</summary>
                <div className="layer-field-list">
                  {fields.length ? (
                    fields.map((field) => (
                      <div key={field}>
                        <strong>{field}</strong>
                        <span>{t(fieldSummary(field))}</span>
                      </div>
                    ))
                  ) : (
                    <p className="form-note">{t("没有属性字段")}</p>
                  )}
                </div>
                <button
                  disabled={!editable || busy}
                  onClick={() => openModal("field")}
                >
                  <Plus />{t("添加字段…")}</button>
                <button
                  className="quiet"
                  onClick={() => {
                    setTableOpen(true);
                    openModal(null);
                  }}
                >{t("打开属性表")}</button>
              </details>
              <details open>
                <summary>{t("来源详情")}</summary>
                {active.restored && (
                  <p className="form-note">{t("恢复副本 · ")}{active.restoredFrom}</p>
                )}
                {active.db && (
                  <>
                    <p className="form-note">
                      {t(active.dbConnectionError) ??
                        (active.dbNeedsVerification
                          ? t("数据库已恢复；保存前核对原表记录，编辑仍保留。")
                          : t("保存提交到原数据库表。"))}
                    </p>
                    <button
                      disabled={busy}
                      onClick={() =>
                        void task(async () => {
                          await reconnectDatabaseLayer(active);
                        })
                      }
                    >{t("重连原数据源")}</button>
                  </>
                )}
                <dl>
                  <dt>{t("保存位置")}</dt>
                  <dd>
                    {active.db
                      ? `${active.db.schema}.${active.db.table}`
                      : (active.sourcePath ??
                        (layerSource(active) === "workspace"
                          ? t("仅工作区 · 保存需选择格式与路径")
                          : t("已关联文件")))}
                  </dd>
                  <dt>{t("来源名称")}</dt>
                  <dd>{active.name}</dd>
                  <dt>{t("格式")}</dt>
                  <dd>
                    {active.sourceKind === "shp"
                      ? "Shapefile"
                      : active.sourceKind}
                  </dd>
                  <dt>{t("来源 CRS")}</dt>
                  <dd>{active.originalCrs}</dd>
                  <dt>{t("工作坐标")}</dt>
                  <dd>WGS84 · EPSG:4326</dd>
                  <dt>{t("要素数量")}</dt>
                  <dd>{active.features.length.toLocaleString()}</dd>
                </dl>
                {active.gdb && <>
                  <p className="form-note">{t("GDB 图层只读，可查询、分析和导出；导出仅包含已加载的要素。")}</p>
                  <dl>
                    <dt>{t("GDB 图层")}</dt><dd>{active.gdb.layerName}</dd>
                    <dt>{t("GDB 读取上限")}</dt><dd>{active.gdb.readLimit.toLocaleString()}</dd>
                    <dt>{t("读取范围")}</dt><dd>{active.gdb.bounds?.join(", ") ?? t("未限制范围")}</dd>
                    <dt>{t("读取完整性")}</dt><dd>{t(active.gdb.truncated ? "已达到读取上限，当前不是全层" : "已读取筛选范围内全部要素")}</dd>
                    <dt>{t("坐标转换")}</dt><dd>{t(active.gdb.transformation)}</dd>
                  </dl>
                  <details><summary>{t("原始坐标定义与字段")}</summary><pre className="form-note gdb-coordinate-definition">{active.gdb.sourceCrsWkt}</pre>
                    {active.gdb.fields.map(field => <p className="form-note" key={field.name}>{field.name}{field.alias ? ` (${field.alias})` : ""} · {field.type} · {t(field.nullable ? "允许 NULL" : "非空")}{field.domain ? ` · ${field.domain}` : ""}</p>)}
                  </details>
                </>}
                {!canEdit && !isGdbLayer(active) && (
                  <p className="form-note">{t("当前数据库副本不可编辑，请核对主键及提交状态。")}</p>
                )}
                {active.warnings?.map((warning, index) => (
                  <p className="warning" key={index}>
                    {t(warning)}
                  </p>
                ))}
              </details>
            </div>
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("关闭")}</button>
            </div>
          </Modal>
        )}
        {cellConfirmation && cellDraft && (
          <div
            className="cell-confirmation"
            role="alertdialog"
            aria-label={t("单元格修改确认")}
            aria-modal="false"
            aria-describedby="cell-confirmation-message"
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.preventDefault();
                e.stopPropagation();
                cancelCell();
              }
            }}
          >
            <span id="cell-confirmation-message">{t("应用单元格修改？")}</span>
            <button disabled={busy || !editable} onClick={() => commitCell()}>{t("应用")}</button>
            <button className="quiet" disabled={busy} onClick={cancelCell}>{t("取消")}</button>
          </div>
        )}
        {(modal === "json" || modal === "wkt") && selected && (
          <Modal
            title={
              featurePreview
                ? modal === "json"
                  ? t("JSON属性预览")
                  : t("WKT几何预览")
                : modal === "json"
                  ? t("JSON 属性")
                  : t("WKT 几何")
            }
            onClose={() => openModal(null)}
          >
            <div className="editor-layout">
              <div>
                <label>
                  {modal === "json" ? t("属性内容") : "WGS84 · EPSG:4326"}
                  <textarea
                    aria-label={modal === "json" ? t("JSON 属性") : t("WKT 几何")}
                    value={modal === "json" ? propertyText : wktText}
                    readOnly={featurePreview || !editable || busy}
                    onChange={(e) =>
                      modal === "json"
                        ? setPropertyText(e.target.value)
                        : setWktText(e.target.value)
                    }
                  />
                </label>
              </div>
              <aside>
                <h3>{modal === "json" ? t("属性摘要") : t("几何摘要")}</h3>
                <dl>
                  <dt>{t("图层")}</dt>
                  <dd>{active?.displayName ?? active?.name}</dd>
                  <dt>{t("要素")}</dt>
                  <dd>{selected.id}</dd>
                  <dt>
                    {featurePreview
                      ? modal === "json"
                        ? t("字段")
                        : t("类型")
                      : modal === "json"
                        ? t("草稿字段")
                        : t("草稿类型")}
                  </dt>
                  <dd>{draftError ? t("未通过校验") : t(draftSummary)}</dd>
                  <dt>{t("工作坐标")}</dt>
                  <dd>WGS84</dd>
                </dl>
                {!canEdit && <p className="form-note">{t("当前来源只读")}</p>}
                {draftError && (
                  <p className="inline-error" role="alert">
                    {t(draftError)}
                  </p>
                )}
              </aside>
            </div>
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("关闭")}</button>
              {!featurePreview && (
                <button
                  disabled={!editable || busy || Boolean(draftError)}
                  onClick={modal === "json" ? applyProperties : applyWkt}
                >
                  <Check />
                  {modal === "json" ? t("应用属性") : t("应用几何")}
                </button>
              )}
            </div>
          </Modal>
        )}
        {modal === "field" && (
          <Modal title={t("添加字段")} onClose={() => openModal(null)}>
            <div className="form-grid">
              <label>{t("字段名")}<input
                  aria-label={t("新字段名")}
                  value={newField}
                  onChange={(e) => setNewField(e.target.value)}
                />
              </label>
              <p className="form-note">
                {active?.displayName ?? active?.name} ·{" "}
                {active?.features.length ?? 0}{t(" 个要素，初始值为空字符串。")}</p>
            </div>
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("取消")}</button>
              <button
                disabled={!newField.trim() || !editable || busy}
                onClick={() => {
                  const name = newField.trim();
                  if (name.length > 1024 || fields.length >= 10_000) {
                    setError("字段名最多 1024 个字符，图层最多 10000 个字段");
                    return;
                  }
                  if (fields.includes(name)) {
                    setError("字段已存在，不能覆盖原值");
                    return;
                  }
                  edit(
                    active!.features.map((f) => ({
                      ...f,
                      properties: { ...f.properties, [name]: "" },
                    })),
                    [...fields, name],
                    active!.db
                      ? [
                          ...(active!.schemaChanges ?? []),
                          { kind: "add", name },
                        ]
                      : active!.schemaChanges,
                  );
                  setNewField("");
                  openModal(null);
                }}
              >{t("添加字段")}</button>
            </div>
          </Modal>
        )}
        {(modal === "rename-field" || modal === "delete-field") && active && (
          <Modal
            title={modal === "rename-field" ? t("重命名字段") : t("删除字段")}
            onClose={() => openModal(null)}
          >
            {modal === "rename-field" ? (
              <label>{t("新字段名")}<input
                  aria-label={t("新字段名")}
                  autoFocus
                  value={newField}
                  onChange={(e) => setNewField(e.target.value)}
                />
              </label>
            ) : (
              <p>{t("删除字段“")}{fieldTarget}{t("”及该字段的全部值？保存编辑后同步到来源。")}</p>
            )}
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("取消")}</button>
              <button
                className={modal === "delete-field" ? "danger" : undefined}
                disabled={
                  !editable ||
                  busy ||
                  (modal === "rename-field" && !newField.trim())
                }
                onClick={() => {
                  const rename = modal === "rename-field";
                  const name = newField.trim();
                  if (
                    rename &&
                    (name.length > 1024 ||
                      (fields.includes(name) && name !== fieldTarget))
                  ) {
                    setError("字段名无效或已存在，不能覆盖原值");
                    return;
                  }
                  if (rename && name === fieldTarget) {
                    openModal(null);
                    return;
                  }
                  const features = active.features.map((f) => {
                    const properties = { ...f.properties };
                    if (rename && Object.hasOwn(properties, fieldTarget))
                      properties[name] = properties[fieldTarget];
                    delete properties[fieldTarget];
                    return { ...f, properties };
                  });
                  edit(
                    features,
                    rename
                      ? fields.map((f) => (f === fieldTarget ? name : f))
                      : fields.filter((f) => f !== fieldTarget),
                    active.db
                      ? [
                          ...(active.schemaChanges ?? []),
                          rename
                            ? {
                                kind: "rename",
                                name: fieldTarget,
                                newName: name,
                              }
                            : { kind: "delete", name: fieldTarget },
                        ]
                      : active.schemaChanges,
                  );
                  setLayers((old) =>
                    old.map((l) =>
                      l.id === active.id
                        ? reconcileDisplayFieldChange(
                            l,
                            fieldTarget,
                            rename ? name : undefined,
                          )
                        : l,
                    ),
                  );
                  setNewField("");
                  openModal(null);
                }}
              >
                {modal === "rename-field" ? t("重命名字段") : t("删除字段")}
              </button>
            </div>
          </Modal>
        )}
        {modal === "new-layer" && (
          <Modal
            title={t("新建矢量图层")}
            onClose={() => {
              insertionGroup.current = undefined;
              openModal(null);
            }}
          >
            <div className="form-grid">
              <label>{t("图层名称")}<input
                  autoFocus
                  aria-label={t("矢量图层名称")}
                  maxLength={120}
                  value={newLayerName}
                  onChange={(e) => setNewLayerName(e.target.value)}
                />
              </label>
              <label>{t("几何类型")}<select
                  aria-label={t("矢量几何类型")}
                  value={newGeometryType}
                  onChange={(e) =>
                    setNewGeometryType(e.target.value as typeof newGeometryType)
                  }
                >
                  <option value="Point">{t("点")}</option>
                  <option value="LineString">{t("线")}</option>
                  <option value="Polygon">{t("面")}</option>
                </select>
              </label>
              <label>{t("属性字段（可选）")}<input
                  aria-label={t("矢量属性字段")}
                  placeholder={t("用逗号分隔字段名")}
                  value={newLayerFields}
                  onChange={(e) => setNewLayerFields(e.target.value)}
                />
              </label>
              <p className="form-note">{t("工作坐标为 WGS84。创建后点击编辑按钮开始编辑，保存为 GeoJSON；需要其他格式可导出。")}</p>
            </div>
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("取消")}</button>
              <button
                disabled={!newLayerName.trim() || busy}
                onClick={() => {
                  const fieldNames = newLayerFields
                    .split(/[,，]/)
                    .map((s) => s.trim())
                    .filter(Boolean);
                  if (new Set(fieldNames).size !== fieldNames.length) {
                    setError("字段名不能重复");
                    return;
                  }
                  if (
                    fieldNames.length > 10_000 ||
                    fieldNames.some((field) => field.length > 1024)
                  ) {
                    setError("字段名最多 1024 个字符，图层最多 10000 个字段");
                    return;
                  }
                  const layer = makeLayer(
                    newLayerName.trim().replace(/\.(geojson|json)$/i, "") +
                      ".geojson",
                    [],
                    "geojson",
                    { dirty: true, geometryType: newGeometryType, fieldNames },
                  );
                  addLayers([layer]);
                  setModal(null);
                }}
              >
                <Plus />{t("创建")}</button>
            </div>
          </Modal>
        )}
        {modal === "delete" && (
          <Modal title={t("删除选中要素")} onClose={() => openModal(null)}>
            <p>{t("删除当前选中的 1 个要素？")}</p>
            <div className="modal-actions">
              <button onClick={() => openModal(null)}>{t("取消")}</button>
              <button
                className="danger"
                disabled={
                  !selected ||
                  !editable ||
                  busy ||
                  Boolean(cellDraft) ||
                  Boolean(drawDraft) ||
                  gestureActive
                }
                onClick={() => {
                  edit(active!.features.filter((f) => f.id !== selectedId));
                  setSelectedId(undefined);
                  openModal(null);
                }}
              >{t("删除")}</button>
            </div>
          </Modal>
        )}
        {modal === "db-load" && dbLayers[dbIndex] && (
          <Modal
            title={t("加载数据表")}
            onClose={() => {
              if (!busy) openModal(null);
            }}
          >
            <LoadPanel
              layer={dbLayers[dbIndex]}
              column={dbWktColumn}
              srid={dbSrid}
              engine={dbEngine}
              limit={dbLimit}
              viewport={dbUseViewport}
              busy={busy}
              onColumn={setDbWktColumn}
              onSrid={setDbSrid}
              onLimit={setDbLimit}
              onViewport={setDbUseViewport}
              onLoad={() => void loadDatabase()}
              onClose={() => openModal(null)}
            />
          </Modal>
        )}
        {modal === "close" && (
          <Modal title={t("移除未保存图层")} onClose={() => setModal(null)}>
            <p>{t("将移除“")}{layers.find((layer) => layer.id === closingLayerId)
                ?.displayName ??
                layers.find((layer) => layer.id === closingLayerId)?.name}{t("”，并丢弃该图层的全部未保存修改及未完成编辑。源文件或数据库不会写入这些修改。")}</p>
            <div className="modal-actions">
              <button disabled={busy} onClick={() => setModal(null)}>{t("取消")}</button>
              <button
                className="danger"
                disabled={busy}
                onClick={() => void closeLayer(closingLayerId)}
              >{t("放弃并移除")}</button>
            </div>
          </Modal>
        )}
        {modal === "exit-edit" && (
          <Modal title={t("退出编辑")} onClose={() => setModal(null)}>
            <p>{t("当前图层有未保存的编辑，是否保存后退出？")}</p>
            {(cellDraft || drawDraft) && (
              <p className="form-note">{t("请先完成或取消当前草稿，再保存并退出。")}</p>
            )}
            <div className="modal-actions">
              <button disabled={busy} onClick={() => setModal(null)}>{t("取消")}</button>
              <button
                disabled={busy}
                onClick={() => void task(discardEditingChanges)}
              >{t("不保存退出")}</button>
              <button
                disabled={busy || Boolean(cellDraft) || Boolean(drawDraft)}
                onClick={() => void save(false, true)}
              >{t("保存并退出")}</button>
            </div>
          </Modal>
        )}
        {modal === "quit" && (
          <Modal title={t("退出 zGIS")} onClose={cancelExit}>
            <p>{t("当前图层仍处于编辑模式。")}</p>
            <p className="form-note">{t("退出并保留工作区会保存修改和未完成草稿，下次启动继续编辑。源文件尚未保存；需要保存源文件时，请返回编辑完成保存。")}</p>
            <div className="modal-actions">
              <button disabled={busy} onClick={cancelExit}>{t("返回编辑")}</button>
              <button disabled={busy} onClick={() => void processExit()}>
                {busy ? <LoaderCircle className="spin" /> : <Check />}{t("退出并保留工作区")}</button>
            </div>
          </Modal>
        )}
      </div>
    </ErrorContext.Provider>
  );
}
