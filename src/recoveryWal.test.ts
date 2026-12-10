import { describe, expect, it } from "vitest";
import { makeLayer } from "./domain/core";
import type { DocumentLayer, GeoFeature } from "./domain/types";
import { diffLayerFeaturesForPatch } from "./hooks/useMcpSync";
import {
  applyRecoveryWalEntries,
  diffLayersForRecoveryWal,
  extractRecoveryRevisionFast,
  extractSnapshotMetadataForWal,
  peekRecoveryRevision,
  type WalEntry,
} from "./recoveryWriter";
import { restoreWorkspace, snapshotWorkspaceContent } from "./workspace";
import { collectText } from "./textContent";

function makePointFeature(index: number, extra?: Record<string, unknown>): GeoFeature {
  return {
    id: `f-${index}`,
    geometry: { type: "Point", coordinates: [116 + (index % 100) * 0.001, 39 + Math.floor(index / 100) * 0.001] },
    properties: { name: `item-${index}`, val: index, ...extra },
  };
}

function makeLargeFeatures(count: number): GeoFeature[] {
  const features: GeoFeature[] = new Array(count);
  for (let i = 0; i < count; i++) {
    features[i] = makePointFeature(i);
  }
  return features;
}

describe("diffLayerFeaturesForPatch", () => {
  it("returns null on identical reference (rename-only or unchanged features)", () => {
    const features = makeLargeFeatures(100);
    expect(diffLayerFeaturesForPatch(features, features)).toBeNull();
    expect(diffLayerFeaturesForPatch(features, [...features])).toBeNull();
  });

  it("detects a single-cell update inside a 10,000-feature array", () => {
    const prev = makeLargeFeatures(10_000);
    const next = [...prev];
    next[4_321] = {
      ...prev[4_321],
      properties: { ...prev[4_321].properties, name: "edited-cell" },
    };

    const patch = diffLayerFeaturesForPatch(prev, next);
    expect(patch).toEqual({
      kind: "updateFeatures",
      updates: [
        {
          featureId: "f-4321",
          feature: {
            type: "Feature",
            id: "f-4321",
            geometry: prev[4_321].geometry,
            properties: { name: "edited-cell", val: 4321 },
          },
        },
      ],
    });
  });

  it("detects trailing appended features as updateFeatures", () => {
    const prev = makeLargeFeatures(128);
    const added = makePointFeature(999);
    const next = [...prev, added];

    const patch = diffLayerFeaturesForPatch(prev, next);
    expect(patch).toEqual({
      kind: "updateFeatures",
      updates: [
        {
          featureId: "f-999",
          feature: {
            type: "Feature",
            id: "f-999",
            geometry: added.geometry,
            properties: added.properties,
          },
        },
      ],
    });
  });

  it("detects deletions at start, middle, and end of a 10,000-feature array", () => {
    const prev = makeLargeFeatures(10_000);
    const deleted = new Set(["f-0", "f-5000", "f-9999"]);
    const next = prev.filter((f) => !deleted.has(f.id));

    const patch = diffLayerFeaturesForPatch(prev, next);
    expect(patch).toEqual({
      kind: "deleteFeatures",
      featureIds: ["f-0", "f-5000", "f-9999"],
    });
  });

  it("returns null on large bulk edits or bulk deletions exceeding maxDelta", () => {
    const prev = makeLargeFeatures(10_000);
    const bulkEdited = prev.map((f, i) =>
      i < 257 ? { ...f, properties: { ...f.properties, val: i + 1 } } : f,
    );
    expect(diffLayerFeaturesForPatch(prev, bulkEdited, 256)).toBeNull();

    const bulkDeleted = prev.slice(257);
    expect(diffLayerFeaturesForPatch(prev, bulkDeleted, 256)).toBeNull();
  });

  it("returns null on mixed delete+modify or reordered features", () => {
    const prev = makeLargeFeatures(100);
    const mixed = prev
      .filter((f) => f.id !== "f-10")
      .map((f) => (f.id === "f-20" ? { ...f, properties: { ...f.properties, val: -1 } } : f));
    expect(diffLayerFeaturesForPatch(prev, mixed)).toBeNull();

    const swapped = [...prev];
    [swapped[1], swapped[2]] = [swapped[2], swapped[1]];
    expect(diffLayerFeaturesForPatch(prev, swapped)).toBeNull();
  });
});

describe("diffLayersForRecoveryWal", () => {
  it("detects single-layer rename, small feature edit, and deletion while rejecting structural changes", () => {
    const baseFeatures = makeLargeFeatures(80);
    baseFeatures[5] = { ...baseFeatures[5], sourceFeatureId: "src-5" };
    const l1 = makeLayer("roads.geojson", baseFeatures, "geojson", { dirty: false });
    const l2 = makeLayer("parks.geojson", makeLargeFeatures(10), "geojson", { dirty: false });

    // Rename only
    const renamed: DocumentLayer[] = [{ ...l1, displayName: "Main Roads" }, l2];
    expect(diffLayersForRecoveryWal([l1, l2], renamed, 64)).toEqual({
      kind: "rename",
      layerId: l1.id,
      displayName: "Main Roads",
    });

    // 1-cell feature edit with sourceFeatureId preserved
    const editedFeatures = [...l1.features];
    editedFeatures[5] = {
      ...editedFeatures[5],
      properties: { ...editedFeatures[5].properties, name: "updated" },
    };
    const edited: DocumentLayer[] = [{ ...l1, features: editedFeatures, dirty: true }, l2];
    expect(diffLayersForRecoveryWal([l1, l2], edited, 64)).toEqual({
      kind: "updateFeatures",
      layerId: l1.id,
      updates: [
        {
          featureId: "f-5",
          feature: {
            type: "Feature",
            id: "f-5",
            geometry: editedFeatures[5].geometry,
            properties: { name: "updated", val: 5 },
            sourceFeatureId: "src-5",
          },
        },
      ],
    });

    // Style/color change falls back to full snapshot (returns null)
    const restyled: DocumentLayer[] = [{ ...l1, color: "#ff0000" }, l2];
    expect(diffLayersForRecoveryWal([l1, l2], restyled, 64)).toBeNull();

    // Clean save (dirty becomes false with changed features) falls back to full snapshot
    const cleaned: DocumentLayer[] = [{ ...l1, features: editedFeatures, dirty: false }, l2];
    expect(diffLayersForRecoveryWal([l1, l2], cleaned, 64)).toBeNull();
  });
});

describe("applyRecoveryWalEntries", () => {
  it("ignores entries with rev <= snapshotRevision and returns original array reference", () => {
    const l1 = makeLayer("a.geojson", makeLargeFeatures(5), "geojson", { dirty: false });
    const layers = [l1];
    const entries: WalEntry[] = [
      { rev: 4, ts: 1000, op: { kind: "rename", layerId: l1.id, displayName: "Old" } },
      { rev: 5, ts: 1001, op: { kind: "deleteFeatures", layerId: l1.id, featureIds: ["f-0"] } },
    ];
    const result = applyRecoveryWalEntries(layers, entries, 5);
    expect(result).toBe(layers);
    expect(result[0].displayName).toBeUndefined();
    expect(result[0].features).toHaveLength(5);
  });

  it("applies sequential updates, deletes, and renames immutably while preserving untouched layers and features", () => {
    const f0: GeoFeature = { ...makePointFeature(0), sourceFeatureId: "orig-0" };
    const f1 = makePointFeature(1);
    const f2 = makePointFeature(2);
    const l1 = makeLayer("a.geojson", [f0, f1, f2], "geojson", { dirty: false });
    const l2 = makeLayer("b.geojson", [makePointFeature(10)], "geojson", { dirty: false });
    const originalLayers = [l1, l2];

    const entries: WalEntry[] = [
      // Should be skipped (rev <= 10)
      { rev: 10, ts: 1000, op: { kind: "rename", layerId: l1.id, displayName: "Stale" } },
      // Update f-0 and append f-99
      {
        rev: 11,
        ts: 1001,
        op: {
          kind: "updateFeatures",
          layerId: l1.id,
          updates: [
            {
              featureId: "f-0",
              feature: {
                type: "Feature",
                id: "f-0",
                geometry: { type: "Point", coordinates: [117, 40] },
                properties: { name: "edited-0", val: 42 },
              },
            },
            {
              featureId: "f-99",
              feature: {
                type: "Feature",
                id: "f-99",
                geometry: { type: "Point", coordinates: [118, 41] },
                properties: { name: "new-99" },
              },
            },
          ],
        },
      },
      // Delete f-1
      { rev: 12, ts: 1002, op: { kind: "deleteFeatures", layerId: l1.id, featureIds: ["f-1"] } },
      // Rename l1
      { rev: 13, ts: 1003, op: { kind: "rename", layerId: l1.id, displayName: "Updated A" } },
    ];

    const result = applyRecoveryWalEntries(originalLayers, entries, 10);
    // Input not mutated
    expect(originalLayers[0].features).toHaveLength(3);
    expect(originalLayers[0].displayName).toBeUndefined();
    expect(originalLayers[0].dirty).toBe(false);

    // Untouched layer preserved by exact reference
    expect(result[1]).toBe(l2);

    // Target layer updated cleanly
    expect(result[0].displayName).toBe("Updated A");
    expect(result[0].dirty).toBe(true);
    expect(result[0].features.map((f) => f.id)).toEqual(["f-0", "f-2", "f-99"]);
    expect(result[0].features[0].properties).toEqual({ name: "edited-0", val: 42 });
    expect(result[0].features[0].geometry).toEqual({ type: "Point", coordinates: [117, 40] });
    expect(result[0].features[0].sourceFeatureId).toBe("orig-0");
    // Untouched feature f-2 preserved by exact reference
    expect(result[0].features[1]).toBe(f2);
    expect(result[0].features[2].properties).toEqual({ name: "new-99" });
  });

  it("ignores unknown layerId, unknown op kind, and malformed feature payloads gracefully", () => {
    const l1 = makeLayer("a.geojson", [makePointFeature(0)], "geojson", { dirty: false });
    const entries: WalEntry[] = [
      { rev: 2, ts: 1000, op: { kind: "rename", layerId: "missing-layer", displayName: "Ghost" } },
      { rev: 3, ts: 1001, op: { kind: "unknownOp", layerId: l1.id } },
      {
        rev: 4,
        ts: 1002,
        op: {
          kind: "updateFeatures",
          layerId: l1.id,
          updates: [
            {
              featureId: "f-0",
              feature: {
                type: "Feature",
                id: "f-0",
                // Malformed geometry payload should be skipped safely
                geometry: { type: "Point", coordinates: [Number.NaN, 39] },
                properties: { name: "bad" },
              },
            },
            {
              featureId: "f-0",
              feature: {
                type: "Feature",
                id: "f-0",
                geometry: { type: "InvalidGeometry", coordinates: [] },
                properties: { name: "bad-type" },
              },
            },
          ],
        },
      },
    ];
    const result = applyRecoveryWalEntries([l1], entries, 1);
    expect(result[0]).toBe(l1);
    expect(result[0].features[0].properties.name).toBe("item-0");
  });

  it("replays WAL entries across restoreWorkspace UUID remapping end-to-end", () => {
    const l1 = makeLayer("parcels.geojson", makeLargeFeatures(3), "geojson", { dirty: false });
    const content = snapshotWorkspaceContent([l1], [{ kind: "layer", id: l1.id }]);
    const peekedRev = peekRecoveryRevision(content);
    expect(peekedRev).not.toBeNull();
    const raw = collectText(content);
    expect(extractRecoveryRevisionFast(raw)).toBe(peekedRev);

    const restored = restoreWorkspace(raw);
    // restoreWorkspace allocates a fresh UUID for non-MCP layers
    expect(restored.layers[0].id).not.toBe(l1.id);

    const meta = extractSnapshotMetadataForWal(raw, restored.layers);
    expect(meta.snapshotRevision).toBe(peekedRev);
    expect(meta.layerIdRemap?.get(l1.id)).toBe(restored.layers[0].id);

    const walEntries: WalEntry[] = [
      {
        rev: peekedRev! + 1,
        ts: Date.now(),
        op: {
          kind: "updateFeatures",
          layerId: l1.id,
          updates: [
            {
              featureId: "f-1",
              feature: {
                type: "Feature",
                id: "f-1",
                geometry: l1.features[1].geometry,
                properties: { name: "recovered-from-wal", val: 777 },
              },
            },
          ],
        },
      },
    ];

    const replayed = applyRecoveryWalEntries(
      restored.layers,
      walEntries,
      meta.snapshotRevision,
      meta.layerIdRemap,
    );
    expect(replayed[0].features[1].properties).toEqual({
      name: "recovered-from-wal",
      val: 777,
    });
    expect(replayed[0].dirty).toBe(true);
  });
});
