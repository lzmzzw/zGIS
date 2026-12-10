import { Fill, Stroke, Circle, Style, Text } from "ol/style";
import type { FlatStyle } from "ol/style/flat";
import type { StyleFunction } from "ol/style/Style";
import { asArray } from "ol/color";
import type Feature from "ol/Feature";
import type Geometry from "ol/geom/Geometry";
import GeometryCollection from "ol/geom/GeometryCollection";
import MultiPoint from "ol/geom/MultiPoint";
import MultiLineString from "ol/geom/MultiLineString";
import MultiPolygon from "ol/geom/MultiPolygon";
import type { DocumentLayer } from "./domain/types";
import { categoryColor, graduatedColor, layerLabelTexts } from "./layerDisplay";

export const WEBGL_FEATURE_THRESHOLD = 2_000;
export const MAX_WEBGL_LAYERS = 6;

const WEBGL_FILL_PROPERTY = "_zgisFill";
const WEBGL_STROKE_PROPERTY = "_zgisStroke";

let cachedWebGLSupport: boolean | undefined;

export function supportsWebGL(): boolean {
  if (cachedWebGLSupport !== undefined) return cachedWebGLSupport;
  try {
    if (typeof document === "undefined") {
      cachedWebGLSupport = false;
      return false;
    }
    const canvas = document.createElement("canvas");
    if (!canvas || typeof canvas.getContext !== "function") {
      cachedWebGLSupport = false;
      return false;
    }
    const gl = canvas.getContext("webgl2") ?? canvas.getContext("webgl");
    if (!gl) {
      cachedWebGLSupport = false;
      return false;
    }
    const loseContext = (
      gl as WebGLRenderingContext | WebGL2RenderingContext
    ).getExtension?.("WEBGL_lose_context");
    loseContext?.loseContext();
    cachedWebGLSupport = true;
    return true;
  } catch {
    cachedWebGLSupport = false;
    return false;
  }
}

export function canUseWebGLRenderer(
  layer: DocumentLayer,
  isActiveEditable: boolean,
  webglSupported = supportsWebGL(),
): boolean {
  if (!webglSupported || isActiveEditable || layer.labels) return false;
  if (layer.features.length < WEBGL_FEATURE_THRESHOLD) return false;
  for (let i = 0; i < layer.features.length; i++) {
    if (layer.features[i].geometry?.type === "GeometryCollection") return false;
  }
  return true;
}

function rgbaColor(color: string, opacity: number): string {
  const alpha = Number(Math.max(0, Math.min(1, opacity)).toFixed(4));
  const [r, g, b] = asArray(color);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

export function createWebGLFlatStyle(layer: DocumentLayer): FlatStyle {
  const hasDataColors = Boolean(layer.categorizedStyle || layer.graduatedStyle);
  const fillOpacity = layer.fillOpacity ?? 36 / 255;
  const baseFillColor = layer.fillColor ?? layer.color;
  const strokeWidth = layer.strokeWidth ?? 2;
  const pointRadius = layer.pointRadius ?? 5;
  const circleStrokeWidth = layer.strokeWidth ?? 1;

  let strokeColor: FlatStyle["stroke-color"];
  if (hasDataColors) {
    // OL 10 GPU expression compiler does not implement `coalesce`; all features
    // receive `_zgisStroke` via `applyWebGLThematicColors` before rendering.
    strokeColor = ["get", WEBGL_STROKE_PROPERTY];
  } else if (layer.strokeColor && layer.strokeColor !== layer.color) {
    let hasLines = false;
    let hasNonLines = false;
    for (let i = 0; i < layer.features.length; i++) {
      const type = layer.features[i].geometry?.type;
      if (!type) continue;
      if (type === "LineString" || type === "MultiLineString") hasLines = true;
      else hasNonLines = true;
      if (hasLines && hasNonLines) break;
    }
    if (hasLines && hasNonLines) {
      strokeColor = [
        "case",
        ["==", ["geometry-type"], "LineString"],
        layer.color,
        layer.strokeColor,
      ];
    } else {
      strokeColor = hasLines ? layer.color : layer.strokeColor;
    }
  } else {
    strokeColor = layer.strokeColor ?? layer.color;
  }

  const style: FlatStyle = {
    "fill-color": hasDataColors
      ? ["get", WEBGL_FILL_PROPERTY]
      : rgbaColor(baseFillColor, fillOpacity),
    "stroke-color": strokeColor,
    "stroke-width": strokeWidth,
    "circle-radius": pointRadius,
    "circle-fill-color": hasDataColors
      ? ["get", WEBGL_FILL_PROPERTY]
      : baseFillColor,
    "circle-stroke-color": hasDataColors
      ? ["get", WEBGL_STROKE_PROPERTY]
      : (layer.strokeColor ?? layer.color),
    "circle-stroke-width": circleStrokeWidth,
  };

  if (layer.linePattern === "dashed") {
    style["stroke-line-dash"] = [8, 5];
  } else if (layer.linePattern === "dotted") {
    style["stroke-line-dash"] = [1, 4];
  }

  return style;
}

/**
 * Populates or clears internal OpenLayers-only thematic color properties on OL
 * features without ever mutating `DocumentLayer.features`.
 * Returns `true` if any OL feature property changed.
 */
export function applyWebGLThematicColors(
  layer: DocumentLayer,
  olFeatures: Iterable<Feature<Geometry>>,
): boolean {
  const hasDataColors = Boolean(layer.categorizedStyle || layer.graduatedStyle);
  let changed = false;
  if (!hasDataColors) {
    for (const feature of olFeatures) {
      if (feature.get(WEBGL_FILL_PROPERTY) !== undefined) {
        feature.unset(WEBGL_FILL_PROPERTY, true);
        changed = true;
      }
      if (feature.get(WEBGL_STROKE_PROPERTY) !== undefined) {
        feature.unset(WEBGL_STROKE_PROPERTY, true);
        changed = true;
      }
    }
    return changed;
  }

  const fillOpacity = layer.fillOpacity ?? 36 / 255;
  const configuration = layer.categorizedStyle;
  const graduated = layer.graduatedStyle;
  const colors = new Map<string, string>();
  for (let i = 0; i < layer.features.length; i++) {
    const data = layer.features[i];
    colors.set(
      data.id,
      graduated
        ? graduatedColor(data.properties, graduated)
        : configuration
          ? categoryColor(data.properties, configuration)
          : layer.color,
    );
  }

  for (const feature of olFeatures) {
    const color = colors.get(String(feature.getId())) ?? layer.color;
    const type = feature.getGeometry()?.getType();
    const isLine = type === "LineString" || type === "MultiLineString";
    const isPoint = type === "Point" || type === "MultiPoint";
    const nextFill = isPoint ? color : rgbaColor(color, fillOpacity);
    const nextStroke = isLine ? color : (layer.strokeColor ?? color);
    if (feature.get(WEBGL_FILL_PROPERTY) !== nextFill) {
      feature.set(WEBGL_FILL_PROPERTY, nextFill, true);
      changed = true;
    }
    if (feature.get(WEBGL_STROKE_PROPERTY) !== nextStroke) {
      feature.set(WEBGL_STROKE_PROPERTY, nextStroke, true);
      changed = true;
    }
  }
  return changed;
}

export function geometryDisplayStyle(
  color: string,
  selected = false,
  accent = "#3e73d8",
  width = 2,
  fillColor = color,
  fillOpacity = 36 / 255,
  pointRadius = 5,
  pattern: DocumentLayer["linePattern"] = "solid",
  pointStrokeWidth = 1,
): Style {
  const fillAlpha = Math.round(Math.max(0, Math.min(1, fillOpacity)) * 255)
    .toString(16)
    .padStart(2, "0");
  const fill = selected ? accent : fillColor;
  return new Style({
    stroke: new Stroke({
      color: selected ? accent : color,
      width: selected ? Math.max(2, width) : width,
      lineDash: selected
        ? undefined
        : pattern === "dashed"
          ? [8, 5]
          : pattern === "dotted"
            ? [1, 4]
            : undefined,
    }),
    fill: new Fill({ color: fill + fillAlpha }),
    image: new Circle({
      declutterMode: "none",
      radius: selected ? Math.max(8, pointRadius) : pointRadius,
      fill: new Fill({ color: selected ? accent : fillColor }),
      stroke: new Stroke({
        color: selected ? accent : color,
        width: selected ? Math.max(2, pointStrokeWidth) : pointStrokeWidth,
      }),
    }),
  });
}
/** 属性只从文档读取，不能把业务 geometry 字段复制到 OpenLayers 要素。 */
export function createLayerDisplayStyle(
  layer: DocumentLayer,
): Style | StyleFunction {
  const configuration = layer.categorizedStyle;
  const hasDataColors = Boolean(layer.categorizedStyle || layer.graduatedStyle);
  const colors = new Map(
    hasDataColors
      ? layer.features.map((feature) => [
          feature.id,
          layer.graduatedStyle
            ? graduatedColor(feature.properties, layer.graduatedStyle)
            : configuration
              ? categoryColor(feature.properties, configuration)
              : layer.color,
        ])
      : [],
  );
  const styles = new Map<string, Style>();
  const texts = layerLabelTexts(layer);
  const textStyles = new Map<string, Style>();
  const getStyle = (color: string, line: boolean) => {
    const key = `${color}:${line}`;
    let style = styles.get(key);
    if (!style) {
      style = geometryDisplayStyle(
        line ? color : (layer.strokeColor ?? color),
        false,
        undefined,
        layer.strokeWidth ?? 2,
        hasDataColors ? color : (layer.fillColor ?? color),
        layer.fillOpacity ?? 36 / 255,
        layer.pointRadius ?? 5,
        layer.linePattern,
        layer.strokeWidth ?? 1,
      );
      styles.set(key, style);
    }
    return style;
  };
  // With no separate border, a single OL style also handles mixed collections.
  if (!hasDataColors && !layer.labels && !layer.strokeColor)
    return getStyle(layer.color, false);
  return (feature) => {
    const color = colors.get(String(feature.getId())) ?? layer.color;
    const geometry = feature.getGeometry();
    const type = geometry?.getType();
    let style: Style | Style[];
    if (geometry instanceof GeometryCollection && layer.strokeColor) {
      // Split only the drawing styles; retain the original feature and geometry.
      style = [false, true].map((line) => {
        const key = `${color}:collection:${line}`;
        let cached = styles.get(key);
        if (!cached) {
          cached = getStyle(color, line).clone();
          cached.setGeometry((feature) => {
            const collection = feature.getGeometry();
            if (!(collection instanceof GeometryCollection)) return undefined;
            return new GeometryCollection(
              collection
                .getGeometriesArrayRecursive()
                .filter(
                  (part) =>
                    (part.getType() === "LineString" ||
                      part.getType() === "MultiLineString") === line,
                ),
            );
          });
          styles.set(key, cached);
        }
        return cached;
      });
    } else
      style = getStyle(
        color,
        type === "LineString" || type === "MultiLineString",
      );
    const text = texts.get(String(feature.getId()));
    if (!text || !layer.labels) return style;
    let textStyle = textStyles.get(text);
    if (!textStyle) {
      textStyle = new Style({
        // 多部件只标注首个部件，避免单条要素绕过文字数量预算。
        geometry: (feature) => {
          const geometry = feature.getGeometry();
          if (geometry instanceof MultiPoint)
            return geometry.getPoint(0) ?? undefined;
          if (geometry instanceof MultiLineString)
            return geometry.getLineString(0) ?? undefined;
          if (geometry instanceof MultiPolygon)
            return geometry.getPolygon(0) ?? undefined;
          return geometry;
        },
        text: new Text({
          text,
          font: `${layer.labels.fontSize}px sans-serif`,
          fill: new Fill({ color: layer.labels.color }),
          stroke:
            layer.labels.haloWidth > 0
              ? new Stroke({
                  color: layer.labels.haloColor,
                  width: layer.labels.haloWidth,
                })
              : undefined,
          offsetY: -12,
          overflow: false,
          padding: [2, 2, 2, 2],
          declutterMode: "declutter",
        }),
      });
      textStyles.set(text, textStyle);
    }
    return [...(Array.isArray(style) ? style : [style]), textStyle];
  };
}
