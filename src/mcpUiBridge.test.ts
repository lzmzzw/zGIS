import { describe, expect, it } from "vitest";
import type { DocumentLayer } from "./domain/types";
import {
  applyFeatureAttributeUpdates,
  applyFeatureDeletions,
  buildLayerStylePatch,
  formatAgentContextPrompt,
  formatByteSize,
  summarizeLayerForAgent,
  type AgentContextSnapshot,
} from "./mcpUiBridge";

function sampleLayer(): DocumentLayer {
  return {
    id: "layer-1",
    name: "parcels.geojson",
    displayName: "地块图层",
    visible: true,
    color: "#16856b",
    sourceKind: "geojson",
    crs: "EPSG:4326",
    dirty: false,
    fieldNames: ["name", "category", "area"],
    features: [
      {
        id: "f1",
        geometry: { type: "Point", coordinates: [114.3, 30.5] },
        properties: { name: "地块A", category: "商业", area: 120 },
        dbKey: { pk: 1 },
        baseline: { area: 120 },
      },
      {
        id: "f2",
        geometry: { type: "Point", coordinates: [114.35, 30.55] },
        properties: { name: "地块B", category: "住宅", area: 450 },
      },
      {
        id: "f3",
        geometry: { type: "Point", coordinates: [114.4, 30.6] },
        properties: { name: "地块C", category: "商业", area: 980 },
      },
    ],
  };
}

describe("buildLayerStylePatch", () => {
  it("applies single style parameters and clears thematic styles", () => {
    const layer = sampleLayer();
    layer.categorizedStyle = {
      field: "category",
      categories: [{ value: "商业", color: "#3978b8" }],
      otherColor: "#7c8794",
      nullColor: "#b8b8b8",
      missingColor: "#565e68",
    };

    const patch = buildLayerStylePatch(layer, {
      mode: "single",
      color: "#FF5500",
      fillColor: "#112233",
      strokeColor: "#445566",
      opacity: 0.8,
      fillOpacity: 0.35,
      strokeWidth: 3.5,
      pointRadius: 8,
      linePattern: "dashed",
    });

    expect(patch.color).toBe("#ff5500");
    expect(patch.fillColor).toBe("#112233");
    expect(patch.strokeColor).toBe("#445566");
    expect(patch.opacity).toBe(0.8);
    expect(patch.fillOpacity).toBe(0.35);
    expect(patch.strokeWidth).toBe(3.5);
    expect(patch.pointRadius).toBe(8);
    expect(patch.linePattern).toBe("dashed");
    expect(patch.categorizedStyle).toBeUndefined();
    expect(patch.graduatedStyle).toBeUndefined();
  });

  it("builds categorized style and clears graduated style", () => {
    const layer = sampleLayer();
    const patch = buildLayerStylePatch(layer, {
      mode: "categorized",
      field: "category",
    });

    expect(patch.categorizedStyle?.field).toBe("category");
    expect(patch.categorizedStyle?.categories.map((c) => c.value)).toEqual([
      "商业",
      "住宅",
    ]);
    expect(patch.graduatedStyle).toBeUndefined();
  });

  it("builds graduated style with quantile and manual breaks", () => {
    const layer = sampleLayer();
    const quantile = buildLayerStylePatch(layer, {
      mode: "graduated",
      field: "area",
      method: "quantile",
      classes: 3,
    });
    expect(quantile.graduatedStyle?.field).toBe("area");
    expect(quantile.graduatedStyle?.method).toBe("quantile");
    expect(quantile.graduatedStyle?.colors.length).toBeGreaterThanOrEqual(2);
    expect(quantile.categorizedStyle).toBeUndefined();

    const manual = buildLayerStylePatch(layer, {
      mode: "graduated",
      field: "area",
      method: "manual",
      breaks: [200, 600],
    });
    expect(manual.graduatedStyle?.breaks).toEqual([200, 600]);
    expect(manual.graduatedStyle?.colors).toHaveLength(3);
  });

  it("enables, updates, and disables labels cleanly", () => {
    const layer = sampleLayer();
    const enabled = buildLayerStylePatch(layer, {
      labels: {
        enabled: true,
        field: "name",
        fontSize: 16,
        color: "#111111",
        haloColor: "#ffffff",
        haloWidth: 2,
      },
    });
    expect(enabled.labels).toEqual({
      field: "name",
      fontSize: 16,
      color: "#111111",
      haloColor: "#ffffff",
      haloWidth: 2,
    });

    const disabled = buildLayerStylePatch(
      { ...layer, labels: enabled.labels },
      { labels: { enabled: false } },
    );
    expect(disabled.labels).toBeUndefined();
  });

  it("resets overrides in clear mode", () => {
    const layer = {
      ...sampleLayer(),
      fillColor: "#112233",
      strokeWidth: 4,
      opacity: 0.5,
      linePattern: "dotted" as const,
      labels: {
        field: "name",
        fontSize: 14,
        color: "#000000",
        haloColor: "#ffffff",
        haloWidth: 2,
      },
    };
    const cleared = buildLayerStylePatch(layer, { mode: "clear" });
    expect(cleared.fillColor).toBeUndefined();
    expect(cleared.strokeWidth).toBeUndefined();
    expect(cleared.linePattern).toBeUndefined();
    expect(cleared.opacity).toBe(1);
    expect(cleared.labels).toBeUndefined();
    expect(cleared.categorizedStyle).toBeUndefined();
    expect(cleared.graduatedStyle).toBeUndefined();
  });

  it("throws concise Chinese errors on invalid style inputs", () => {
    const layer = sampleLayer();
    expect(() => buildLayerStylePatch(layer, {})).toThrow("请至少提供一项样式参数");
    expect(() =>
      buildLayerStylePatch(layer, { mode: "heatmap" }),
    ).toThrow("样式模式无效");
    expect(() =>
      buildLayerStylePatch(layer, { color: "red" }),
    ).toThrow("颜色格式无效");
    expect(() =>
      buildLayerStylePatch(layer, { opacity: 1.5 }),
    ).toThrow("图层透明度须为 0 至 1");
    expect(() =>
      buildLayerStylePatch(layer, { strokeWidth: 0.1 }),
    ).toThrow("线宽须为 0.5 至 20");
    expect(() =>
      buildLayerStylePatch(layer, { pointRadius: 50 }),
    ).toThrow("点半径须为 1 至 30");
    expect(() =>
      buildLayerStylePatch(layer, { linePattern: "zigzag" }),
    ).toThrow("线型无效");
    expect(() =>
      buildLayerStylePatch(layer, { mode: "categorized", field: "unknown" }),
    ).toThrow("不存在于当前图层");
    expect(() =>
      buildLayerStylePatch(layer, {
        labels: { enabled: true, field: "name", fontSize: 100 },
      }),
    ).toThrow("标注参数无效");
  });
});

describe("applyFeatureAttributeUpdates", () => {
  it("sets/unsets attributes, appends new fields, preserves geometry/dbKey/baseline, and reports missing IDs", () => {
    const layer = sampleLayer();
    const res = applyFeatureAttributeUpdates(layer, [
      {
        featureId: "f1",
        set: { area: 180, status: "已核查" },
        unset: ["category"],
      },
      {
        featureId: "f-missing",
        set: { status: "忽略" },
      },
    ]);

    expect(res.updatedCount).toBe(1);
    expect(res.missingIds).toEqual(["f-missing"]);
    expect(res.fieldNames).toEqual(["name", "category", "area", "status"]);

    const f1 = res.features[0];
    expect(f1.id).toBe("f1");
    expect(f1.geometry).toEqual(layer.features[0].geometry);
    expect(f1.dbKey).toEqual({ pk: 1 });
    expect(f1.baseline).toEqual({ area: 120 });
    expect(f1.properties).toEqual({
      name: "地块A",
      area: 180,
      status: "已核查",
    });
    // Untouched feature keeps original reference
    expect(res.features[1]).toBe(layer.features[1]);
  });

  it("rejects empty or malformed update payloads", () => {
    const layer = sampleLayer();
    expect(() => applyFeatureAttributeUpdates(layer, [])).toThrow(
      "属性更新列表不能为空",
    );
    expect(() =>
      applyFeatureAttributeUpdates(layer, [{ featureId: "f1" }]),
    ).toThrow("至少需包含 set 或 unset");
    expect(() =>
      applyFeatureAttributeUpdates(layer, [
        { featureId: "f1", set: { constructor: "bad" } },
      ]),
    ).toThrow("无效");
  });
});

describe("applyFeatureDeletions", () => {
  it("deletes matching features and reports missing IDs", () => {
    const layer = sampleLayer();
    const res = applyFeatureDeletions(layer, ["f2", "f-none", "f2"]);

    expect(res.deletedCount).toBe(1);
    expect(res.missingIds).toEqual(["f-none"]);
    expect(res.features.map((f) => f.id)).toEqual(["f1", "f3"]);
  });

  it("rejects empty or invalid deletion lists", () => {
    const layer = sampleLayer();
    expect(() => applyFeatureDeletions(layer, [])).toThrow("待删除要素列表不能为空");
    expect(() => applyFeatureDeletions(layer, [""])).toThrow("非空字符串");
  });
});

describe("formatAgentContextPrompt & formatByteSize", () => {
  const layer = sampleLayer();
  const summary = summarizeLayerForAgent(layer);
  const snapshot: AgentContextSnapshot = {
    activeLayer: summary,
    selectedFeatureIds: ["f1", "f3"],
    viewportBbox: [114.2, 30.4, 114.5, 30.7],
    layers: [
      summary,
      {
        id: "layer-2",
        name: "roads.shp",
        visible: false,
        featureCount: 12,
        geometryType: "LineString",
        fields: ["road_name"],
      },
    ],
  };

  it("formats full context concisely without leaking sensitive data", () => {
    const text = formatAgentContextPrompt(snapshot, "full");
    expect(text).toContain("[zGIS 当前上下文]");
    expect(text).toContain("地块图层");
    expect(text).toContain("id=layer-1");
    expect(text).toContain("字段(3): name, category, area");
    expect(text).toContain("已选中要素(2): f1, f3");
    expect(text).toContain("视口范围(WGS84): [114.20000, 30.40000, 114.50000, 30.70000]");
    expect(text).toContain("工作区图层(2)");
  });

  it("formats selection and layers modes accurately", () => {
    const sel = formatAgentContextPrompt(snapshot, "selection");
    expect(sel).toContain("[zGIS 选中要素]");
    expect(sel).toContain("f1, f3");

    const emptySel = formatAgentContextPrompt(
      { ...snapshot, selectedFeatureIds: [] },
      "selection",
    );
    expect(emptySel).toContain("当前未选中任何要素");

    const list = formatAgentContextPrompt(snapshot, "layers");
    expect(list).toContain("[zGIS 图层清单 (2)]");
    expect(list).toContain("地块图层 (id=layer-1, Point, 3要素, 可见/当前)");
    expect(list).toContain("roads.shp (id=layer-2, LineString, 12要素, 隐藏)");
  });

  it("formats byte sizes readably", () => {
    expect(formatByteSize(0)).toBe("0 B");
    expect(formatByteSize(512)).toBe("512 B");
    expect(formatByteSize(2048)).toBe("2.0 KB");
    expect(formatByteSize(3 * 1024 * 1024)).toBe("3.0 MB");
  });
});
