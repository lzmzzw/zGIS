import { describe, expect, it } from "vitest";
import type { Geometry as GeoJsonGeometry } from "geojson";
import Feature from "ol/Feature";
import GeoJSON from "ol/format/GeoJSON";
import type Geometry from "ol/geom/Geometry";
import { parseLiteralStyle } from "ol/render/webgl/style";
import CircleStyle from "ol/style/Circle";
import type Style from "ol/style/Style";
import { makeLayer } from "./domain";
import type { DocumentLayer, GeoFeature } from "./domain/types";
import {
  createCategorizedStyle,
  createGraduatedStyle,
  createLayerLabels,
} from "./layerDisplay";
import {
  applyWebGLThematicColors,
  canUseWebGLRenderer,
  createLayerDisplayStyle,
  createWebGLFlatStyle,
  geometryDisplayStyle,
  MAX_WEBGL_LAYERS,
  supportsWebGL,
  WEBGL_FEATURE_THRESHOLD,
} from "./mapDisplayStyle";

const point: GeoJsonGeometry = { type: "Point", coordinates: [114, 30] };
const line: GeoJsonGeometry = {
  type: "LineString",
  coordinates: [
    [114, 30],
    [115, 31],
  ],
};
const polygon: GeoJsonGeometry = {
  type: "Polygon",
  coordinates: [
    [
      [114, 30],
      [115, 30],
      [115, 31],
      [114, 30],
    ],
  ],
};
const format = new GeoJSON();

function makeFeatures(
  count: number,
  geometry: GeoJsonGeometry | null = point,
): GeoFeature[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `f-${index}`,
    geometry,
    properties: { kind: index % 2 === 0 ? "A" : "B", score: index },
  }));
}

function makeOlFeature(geometry: GeoJsonGeometry, id: string): Feature<Geometry> {
  const feature = format.readFeature({
    type: "Feature",
    geometry,
    properties: {},
  }) as Feature<Geometry>;
  feature.setId(id);
  return feature;
}

describe("WebGL renderer eligibility and constants", () => {
  it("exports expected WebGL threshold and context budget constants", () => {
    expect(WEBGL_FEATURE_THRESHOLD).toBe(2_000);
    expect(MAX_WEBGL_LAYERS).toBe(6);
  });

  it("checks WebGL support safely without throwing in non-GPU environments", () => {
    expect(typeof supportsWebGL()).toBe("boolean");
  });

  it("enforces threshold, editability, labels, GeometryCollection, and WebGL support gates", () => {
    const belowThreshold = makeLayer(
      "small.geojson",
      makeFeatures(WEBGL_FEATURE_THRESHOLD - 1),
      "geojson",
    );
    expect(canUseWebGLRenderer(belowThreshold, false, true)).toBe(false);

    const atThreshold = makeLayer(
      "large.geojson",
      makeFeatures(WEBGL_FEATURE_THRESHOLD),
      "geojson",
    );
    expect(canUseWebGLRenderer(atThreshold, false, true)).toBe(true);
    expect(canUseWebGLRenderer(atThreshold, true, true)).toBe(false);
    expect(canUseWebGLRenderer(atThreshold, false, false)).toBe(false);

    const labeled: DocumentLayer = {
      ...atThreshold,
      labels: createLayerLabels("kind"),
    };
    expect(canUseWebGLRenderer(labeled, false, true)).toBe(false);

    const withCollection = makeLayer(
      "collection.geojson",
      [
        ...makeFeatures(WEBGL_FEATURE_THRESHOLD - 1),
        {
          id: "gc",
          geometry: { type: "GeometryCollection", geometries: [point, line] },
          properties: {},
        },
      ],
      "geojson",
    );
    expect(canUseWebGLRenderer(withCollection, false, true)).toBe(false);

    const withNullGeom = makeLayer(
      "null-geom.geojson",
      makeFeatures(WEBGL_FEATURE_THRESHOLD, null),
      "geojson",
    );
    expect(canUseWebGLRenderer(withNullGeom, false, true)).toBe(true);
  });
});

describe("createWebGLFlatStyle", () => {
  it("maps single-color defaults and custom geometry style properties", () => {
    const baseLayer = makeLayer("single.geojson", makeFeatures(1, polygon), "geojson", {
      color: "#123456",
    });
    const defaults = createWebGLFlatStyle(baseLayer);
    expect(defaults["fill-color"]).toBe("rgba(18, 52, 86, 0.1412)");
    expect(defaults["stroke-color"]).toBe("#123456");
    expect(defaults["stroke-width"]).toBe(2);
    expect(defaults["stroke-line-dash"]).toBeUndefined();
    expect(defaults["circle-radius"]).toBe(5);
    expect(defaults["circle-fill-color"]).toBe("#123456");
    expect(defaults["circle-stroke-color"]).toBe("#123456");
    expect(defaults["circle-stroke-width"]).toBe(1);
    expect(() => parseLiteralStyle(defaults)).not.toThrow();

    const customLayer = makeLayer("custom.geojson", makeFeatures(1, polygon), "geojson", {
      color: "#123456",
      fillColor: "#ff6600",
      strokeColor: "#224466",
      fillOpacity: 0.5,
      strokeWidth: 4,
      pointRadius: 12,
      linePattern: "dashed",
    });
    const custom = createWebGLFlatStyle(customLayer);
    expect(custom["fill-color"]).toBe("rgba(255, 102, 0, 0.5)");
    expect(custom["stroke-color"]).toBe("#224466");
    expect(custom["stroke-width"]).toBe(4);
    expect(custom["stroke-line-dash"]).toEqual([8, 5]);
    expect(custom["circle-radius"]).toBe(12);
    expect(custom["circle-fill-color"]).toBe("#ff6600");
    expect(custom["circle-stroke-color"]).toBe("#224466");
    expect(custom["circle-stroke-width"]).toBe(4);
    expect(() => parseLiteralStyle(custom)).not.toThrow();
  });

  it("maps line patterns and mixed LineString/Polygon independent stroke colors", () => {
    const dotted = createWebGLFlatStyle(
      makeLayer("dotted.geojson", makeFeatures(1, line), "geojson", {
        color: "#aa2244",
        strokeColor: "#112233",
        linePattern: "dotted",
      }),
    );
    expect(dotted["stroke-line-dash"]).toEqual([1, 4]);
    // Pure line layers keep primary color for line strokes, matching Canvas style.
    expect(dotted["stroke-color"]).toBe("#aa2244");
    expect(() => parseLiteralStyle(dotted)).not.toThrow();

    const solid = createWebGLFlatStyle(
      makeLayer("solid.geojson", makeFeatures(1, line), "geojson", {
        color: "#aa2244",
        linePattern: "solid",
      }),
    );
    expect(solid["stroke-line-dash"]).toBeUndefined();

    const mixed = createWebGLFlatStyle(
      makeLayer(
        "mixed.geojson",
        [
          { id: "l", geometry: line, properties: {} },
          { id: "p", geometry: polygon, properties: {} },
        ],
        "geojson",
        { color: "#aa2244", strokeColor: "#112233" },
      ),
    );
    expect(mixed["stroke-color"]).toEqual([
      "case",
      ["==", ["geometry-type"], "LineString"],
      "#aa2244",
      "#112233",
    ]);
    expect(() => parseLiteralStyle(mixed)).not.toThrow();
  });

  it("builds OL 10 GPU-compilable expressions for categorized and graduated styles", () => {
    const features = makeFeatures(4, polygon);
    const catLayer = makeLayer("cat.geojson", features, "geojson", {
      color: "#123456",
    });
    catLayer.categorizedStyle = createCategorizedStyle(catLayer, "kind");
    const catFlat = createWebGLFlatStyle(catLayer);
    expect(catFlat["fill-color"]).toEqual(["get", "_zgisFill"]);
    expect(catFlat["stroke-color"]).toEqual(["get", "_zgisStroke"]);
    expect(catFlat["circle-fill-color"]).toEqual(["get", "_zgisFill"]);
    expect(catFlat["circle-stroke-color"]).toEqual(["get", "_zgisStroke"]);
    const catParsed = parseLiteralStyle(catFlat);
    expect(catParsed.attributes).toHaveProperty("prop__zgisFill");
    expect(catParsed.attributes).toHaveProperty("prop__zgisStroke");

    const gradLayer = makeLayer("grad.geojson", features, "geojson", {
      color: "#123456",
    });
    gradLayer.graduatedStyle = createGraduatedStyle(gradLayer, "score", "equal_interval", 2);
    const gradFlat = createWebGLFlatStyle(gradLayer);
    expect(gradFlat["fill-color"]).toEqual(["get", "_zgisFill"]);
    expect(gradFlat["stroke-color"]).toEqual(["get", "_zgisStroke"]);
    expect(() => parseLiteralStyle(gradFlat)).not.toThrow();
  });
});

describe("applyWebGLThematicColors", () => {
  it("sets OL-only _zgisFill/_zgisStroke without mutating DocumentLayer.features and clears when disabled", () => {
    const layer = makeLayer(
      "thematic.geojson",
      [
        { id: "pt", geometry: point, properties: { kind: "A", score: 10 } },
        { id: "ln", geometry: line, properties: { kind: "B", score: 50 } },
        { id: "pg", geometry: polygon, properties: { kind: "A", score: 90 } },
      ],
      "geojson",
      {
        color: "#123456",
        strokeColor: "#224466",
        fillOpacity: 0.5,
      },
    );
    layer.categorizedStyle = createCategorizedStyle(layer, "kind");
    layer.categorizedStyle.categories[0].color = "#00aa77";
    layer.categorizedStyle.categories[1].color = "#cc3344";

    const beforeSnapshot = JSON.stringify(layer.features);
    const olPt = makeOlFeature(point, "pt");
    const olLn = makeOlFeature(line, "ln");
    const olPg = makeOlFeature(polygon, "pg");
    const olFeatures = [olPt, olLn, olPg];

    expect(applyWebGLThematicColors(layer, olFeatures)).toBe(true);
    // Point gets opaque thematic fill and independent strokeColor.
    expect(olPt.get("_zgisFill")).toBe("#00aa77");
    expect(olPt.get("_zgisStroke")).toBe("#224466");
    // Line gets thematic stroke ignoring independent strokeColor.
    expect(olLn.get("_zgisStroke")).toBe("#cc3344");
    // Polygon gets fillOpacity thematic RGBA fill and independent strokeColor.
    expect(olPg.get("_zgisFill")).toBe("rgba(0, 170, 119, 0.5)");
    expect(olPg.get("_zgisStroke")).toBe("#224466");
    // Re-running with identical data is a no-op.
    expect(applyWebGLThematicColors(layer, olFeatures)).toBe(false);
    // DocumentLayer.features must remain completely untouched.
    expect(JSON.stringify(layer.features)).toBe(beforeSnapshot);
    expect(layer.features.every((f) => !("_zgisFill" in f.properties) && !("_zgisStroke" in f.properties))).toBe(true);

    // Switching to graduated style updates OL feature colors.
    const gradLayer: DocumentLayer = {
      ...layer,
      categorizedStyle: undefined,
      graduatedStyle: createGraduatedStyle(layer, "score", "equal_interval", 2),
    };
    gradLayer.graduatedStyle!.colors = ["#112233", "#445566"];
    expect(applyWebGLThematicColors(gradLayer, olFeatures)).toBe(true);
    expect(olPt.get("_zgisFill")).toBe("#112233");
    expect(olPg.get("_zgisFill")).toBe("rgba(68, 85, 102, 0.5)");
    expect(JSON.stringify(layer.features)).toBe(beforeSnapshot);

    // Clearing thematic style unsets OL-only internal properties.
    const plainLayer: DocumentLayer = {
      ...layer,
      categorizedStyle: undefined,
      graduatedStyle: undefined,
    };
    expect(applyWebGLThematicColors(plainLayer, olFeatures)).toBe(true);
    expect(olPt.get("_zgisFill")).toBeUndefined();
    expect(olPt.get("_zgisStroke")).toBeUndefined();
    expect(olPg.get("_zgisFill")).toBeUndefined();
    expect(olPg.get("_zgisStroke")).toBeUndefined();
    expect(applyWebGLThematicColors(plainLayer, olFeatures)).toBe(false);
  });
});

describe("Canvas VectorLayer style backward compatibility", () => {
  it("preserves geometryDisplayStyle and createLayerDisplayStyle parity", () => {
    const layer = makeLayer(
      "canvas.geojson",
      [{ id: "p1", geometry: polygon, properties: { kind: "A" } }],
      "geojson",
      {
        color: "#123456",
        fillColor: "#ff6600",
        strokeColor: "#224466",
        fillOpacity: 1,
        strokeWidth: 3,
        pointRadius: 9,
        linePattern: "dashed",
      },
    );
    const render = createLayerDisplayStyle(layer);
    const olPoly = makeOlFeature(polygon, "p1");
    const result = (typeof render === "function" ? render(olPoly, 1) : render) as Style;
    expect(result.getFill()?.getColor()).toBe("#ff6600ff");
    expect(result.getStroke()?.getColor()).toBe("#224466");
    expect(result.getStroke()?.getWidth()).toBe(3);
    expect(result.getStroke()?.getLineDash()).toEqual([8, 5]);
    const circle = result.getImage() as CircleStyle;
    expect(circle.getRadius()).toBe(9);
    expect(circle.getFill()?.getColor()).toBe("#ff6600");
    expect(circle.getStroke()?.getColor()).toBe("#224466");

    const selected = geometryDisplayStyle("#123456", true, "#3e73d8", 1, "#ff6600", 0.5, 4);
    expect(selected.getStroke()?.getColor()).toBe("#3e73d8");
    expect(selected.getStroke()?.getWidth()).toBe(2);
    expect((selected.getImage() as CircleStyle).getRadius()).toBe(8);
  });
});
