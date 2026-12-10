import fc from "fast-check";
import { describe, expect, it } from "vitest";
import { makeLayer, type DocumentLayer, type GeoFeature } from "./domain/core";
import { safeGdbSource } from "./gdb";
import {
  moveTreeNode,
  reconcileTree,
  type DropPosition,
  type LayerTreeNode,
} from "./layerTree";
import {
  applyFeatureAttributeUpdates,
  applyFeatureDeletions,
  revertFeatureAttributePatch,
  revertFeatureDeletionPatch,
} from "./mcpUiBridge";
import {
  boundedRecoveryHistory,
  restoreWorkspace,
  selectRecoverySnapshot,
  snapshotWorkspace,
  type WorkspaceEditSession,
} from "./workspace";

const SEED = 20260410;

const safeFieldNameArb = fc
  .stringMatching(/^[a-z][a-z0-9_]{0,11}$/)
  .filter(
    (k) => k !== "__proto__" && k !== "constructor" && k !== "prototype",
  );

const safeScalarValueArb = fc.oneof(
  fc.string({ maxLength: 24 }),
  fc.integer({ min: -100_000, max: 100_000 }),
  fc.boolean(),
  fc.constant(null),
);

const pointFeatureArb = (id: string): fc.Arbitrary<GeoFeature> =>
  fc
    .tuple(
      fc.double({ min: -180, max: 180, noNaN: true, noDefaultInfinity: true }),
      fc.double({ min: -90, max: 90, noNaN: true, noDefaultInfinity: true }),
      fc.dictionary(safeFieldNameArb, safeScalarValueArb, { maxKeys: 5 }),
    )
    .map(([lon, lat, properties]) => ({
      id,
      geometry: { type: "Point", coordinates: [lon, lat] },
      properties,
    }));

const corruptJsonArb = fc.oneof(
  fc.constant("{"),
  fc.constant("[1, 2"),
  fc.constant("not-json"),
  fc.constant('{"version":3,'),
  fc.constant(""),
  fc.constant("null"),
  fc.constant("42"),
  fc.constant('"just-a-string"'),
  fc.string({ minLength: 1, maxLength: 40 }).filter((s) => {
    try {
      const parsed: unknown = JSON.parse(s);
      return !(
        Array.isArray(parsed) ||
        (parsed !== null && typeof parsed === "object")
      );
    } catch {
      return true;
    }
  }),
);

describe("PBT 1: selectRecoverySnapshot (INV-3.3)", () => {
  it("∀(validNative, corruptLocal): never selects corrupt JSON over valid JSON (legacy or versioned)", () => {
    const validSnapshotArb = fc.oneof(
      fc.constant(JSON.stringify({ version: 2, layers: [], tree: [] })),
      fc.constant(JSON.stringify([])),
      fc
        .integer({ min: 1, max: 1_000_000 })
        .map((rev) =>
          JSON.stringify({
            version: 3,
            recoveryRevision: rev,
            layers: [],
            tree: [],
          }),
        ),
    );

    fc.assert(
      fc.property(validSnapshotArb, corruptJsonArb, (validSnap, corrupt) => {
        expect(selectRecoverySnapshot(validSnap, corrupt)).toBe(validSnap);
        expect(selectRecoverySnapshot(corrupt, validSnap)).toBe(validSnap);
      }),
      { seed: SEED, numRuns: 100 },
    );
  });

  it("∀(rev1, rev2): strictly selects higher recoveryRevision; ties prefer native", () => {
    const revArb = fc.integer({ min: 0, max: 100_000 });
    const makeSnap = (rev: number, tag: string) =>
      rev === 0
        ? JSON.stringify({ version: 2, tag, layers: [], tree: [] })
        : JSON.stringify({
            version: 3,
            recoveryRevision: rev,
            tag,
            layers: [],
            tree: [],
          });

    fc.assert(
      fc.property(revArb, revArb, (rev1, rev2) => {
        const nativeSnap = makeSnap(rev1, "native");
        const localSnap = makeSnap(rev2, "local");
        const chosen = selectRecoverySnapshot(nativeSnap, localSnap);
        if (rev2 > rev1) {
          expect(chosen).toBe(localSnap);
        } else {
          expect(chosen).toBe(nativeSnap);
        }
      }),
      { seed: SEED, numRuns: 100 },
    );
  });
});

describe("PBT 2: boundedRecoveryHistory", () => {
  it("∀(undo, redo, budget): enforces <=30 frames, feature budget, and fieldNames alignment", () => {
    const makeFrame = (prefix: string, count: number): GeoFeature[] =>
      Array.from({ length: count }, (_, i) => ({
        id: `${prefix}-${i}`,
        geometry: null,
        properties: {},
      }));

    const frameCountsArb = fc.array(fc.integer({ min: 0, max: 12 }), {
      minLength: 0,
      maxLength: 45,
    });
    const budgetArb = fc.integer({ min: 0, max: 120 });

    fc.assert(
      fc.property(
        frameCountsArb,
        frameCountsArb,
        fc.option(fc.integer({ min: 0, max: 20 }), { nil: undefined }),
        budgetArb,
        (undoCounts, redoCounts, baselineCount, budget) => {
          const undo = undoCounts.map((c, i) => makeFrame(`u${i}`, c));
          const redo = redoCounts.map((c, i) => makeFrame(`r${i}`, c));
          const undoFieldNames = undoCounts.map((_, i) => [`uf_${i}`]);
          const redoFieldNames = redoCounts.map((_, i) => [`rf_${i}`]);
          const baseline =
            baselineCount !== undefined
              ? {
                  features: makeFrame("base", baselineCount),
                  dirty: false,
                }
              : undefined;

          const res = boundedRecoveryHistory(
            { undo, redo, undoFieldNames, redoFieldNames, baseline },
            budget,
          );

          expect(res.undo.length).toBeLessThanOrEqual(30);
          expect(res.redo.length).toBeLessThanOrEqual(30);

          const totalFeatures =
            (res.baseline?.features.length ?? 0) +
            res.undo.reduce((sum, f) => sum + f.length, 0) +
            res.redo.reduce((sum, f) => sum + f.length, 0);
          expect(totalFeatures).toBeLessThanOrEqual(budget);

          expect(res.undoFieldNames?.length).toBe(res.undo.length);
          expect(res.redoFieldNames?.length).toBe(res.redo.length);
        },
      ),
      { seed: SEED, numRuns: 100 },
    );
  });
});

describe("PBT 3: safeGdbSource (8dabd63)", () => {
  it("∀b ∈ {undefined, null, validWgs84Bbox}: succeeds, null => undefined, valid bbox preserved", () => {
    const validWgs84BboxArb = fc
      .tuple(
        fc.double({ min: -180, max: 179.9, noNaN: true, noDefaultInfinity: true }),
        fc.double({ min: -90, max: 89.9, noNaN: true, noDefaultInfinity: true }),
        fc.double({ min: 0.001, max: 180, noNaN: true, noDefaultInfinity: true }),
        fc.double({ min: 0.001, max: 90, noNaN: true, noDefaultInfinity: true }),
      )
      .map(([w, s, dw, ds]) => [
        w,
        s,
        Math.min(180, w + dw),
        Math.min(90, s + ds),
      ])
      .filter(([w, s, e, n]) => w < e && s < n);

    const boundsArb = fc.oneof(
      fc.constant(undefined),
      fc.constant(null),
      validWgs84BboxArb,
    );

    fc.assert(
      fc.property(boundsArb, (bounds) => {
        const raw = {
          layerName: "roads",
          fingerprint: "fp-123",
          sourceCrs: "EPSG:4326",
          sourceCrsWkt: 'GEOGCS["WGS 84"]',
          geometryType: "LineString",
          transformation: "none",
          fields: [{ name: "road_id", type: "Integer", nullable: false }],
          readLimit: 10_000,
          loadedCount: 5,
          truncated: false,
          bounds,
        };
        const result = safeGdbSource(raw);
        if (bounds === null || bounds === undefined) {
          expect(result.bounds).toBeUndefined();
        } else {
          expect(result.bounds).toEqual(bounds);
          expect(result.bounds).not.toBe(bounds);
        }
      }),
      { seed: SEED, numRuns: 100 },
    );
  });
});

describe("PBT 4: Read-only vs writable DB layer recovery (9304d37)", () => {
  it("∀keyColumns ∈ {[], nonEmpty}: snapshot/restore succeeds; empty keyColumns yields dbBaseline = []", () => {
    const engineArb = fc.constantFrom("postgis" as const, "mysql" as const);
    const keyColumnsArb = fc.oneof(
      fc.constant([] as string[]),
      fc.uniqueArray(safeFieldNameArb, { minLength: 1, maxLength: 3 }),
    );

    fc.assert(
      fc.property(
        engineArb,
        keyColumnsArb,
        fc.integer({ min: 1, max: 5 }),
        (engine, keyColumns, rowCount) => {
          const isReadOnly = keyColumns.length === 0;
          const features: GeoFeature[] = Array.from(
            { length: rowCount },
            (_, idx) => {
              const dbKey: Record<string, unknown> = {};
              for (const col of keyColumns) dbKey[col] = `${col}-${idx}`;
              return {
                id: `row-${idx}`,
                geometry: { type: "Point", coordinates: [114 + idx * 0.01, 30] },
                properties: { label: `item-${idx}` },
                dbKey,
                baseline: isReadOnly
                  ? {}
                  : { ...dbKey, label: `item-${idx}` },
              };
            },
          );

          const columns = [
            ...keyColumns.map((name) => ({
              name,
              type: "text",
              nullable: false,
            })),
            { name: "label", type: "text", nullable: true },
          ];

          const layer = makeLayer("db_layer", features, engine, {
            dirty: !isReadOnly,
            db: {
              engine,
              sourceId: "src-1",
              connectionId: "ephemeral-conn",
              schema: "public",
              table: "tbl",
              geometryColumn: "geom",
              geometryKind: "geometry",
              srid: 4326,
              keyColumns,
              columns,
            },
            dbBaseline: features,
          });

          const raw = snapshotWorkspace([layer], [
            { kind: "layer", id: layer.id },
          ]);
          const restored = restoreWorkspace(raw);
          expect(restored.layers).toHaveLength(1);
          const restoredLayer = restored.layers[0];
          expect(restoredLayer.db?.keyColumns).toEqual(keyColumns);
          expect(restoredLayer.features).toHaveLength(rowCount);
          if (isReadOnly) {
            expect(restoredLayer.dbBaseline).toEqual([]);
          } else {
            expect(restoredLayer.dbBaseline).toHaveLength(rowCount);
          }
        },
      ),
      { seed: SEED, numRuns: 50 },
    );
  });
});

describe("PBT 5: moveTreeNode (c91580f)", () => {
  function collectLeaves(nodes: LayerTreeNode[]): string[] {
    return nodes.flatMap((n) =>
      n.kind === "layer" ? [n.id] : collectLeaves(n.children),
    );
  }

  function collectAllNodes(nodes: LayerTreeNode[]): LayerTreeNode[] {
    return nodes.flatMap((n) =>
      n.kind === "layer" ? [n] : [n, ...collectAllNodes(n.children)],
    );
  }

  function findGroup(
    nodes: LayerTreeNode[],
    id: string,
  ): Extract<LayerTreeNode, { kind: "group" }> | undefined {
    for (const n of nodes) {
      if (n.kind === "group") {
        if (n.id === id) return n;
        const found = findGroup(n.children, id);
        if (found) return found;
      }
    }
    return undefined;
  }

  function isDescendant(
    nodes: LayerTreeNode[],
    ancestorId: string,
    targetId: string,
  ): boolean {
    const group = findGroup(nodes, ancestorId);
    if (!group) return false;
    return collectAllNodes(group.children).some((n) => n.id === targetId);
  }

  function isAcyclicAndUnique(nodes: LayerTreeNode[]): boolean {
    const visited = new Set<string>();
    const walk = (list: LayerTreeNode[], depth: number): boolean => {
      if (depth > 64) return false;
      for (const n of list) {
        if (visited.has(n.id)) return false;
        visited.add(n.id);
        if (n.kind === "group" && !walk(n.children, depth + 1)) return false;
      }
      return true;
    };
    return walk(nodes, 0);
  }

  // Generate random valid hierarchical layer trees with unique IDs.
  const randomTreeArb: fc.Arbitrary<LayerTreeNode[]> = fc
    .tuple(
      fc.integer({ min: 2, max: 6 }),
      fc.integer({ min: 1, max: 4 }),
      fc.array(fc.integer({ min: 0, max: 100 }), { minLength: 10, maxLength: 20 }),
      fc.array(fc.boolean(), { minLength: 4, maxLength: 8 }),
    )
    .map(([layerCount, groupCount, placements, collapsedFlags]) => {
      const groups: Extract<LayerTreeNode, { kind: "group" }>[] = Array.from(
        { length: groupCount },
        (_, i) => ({
          kind: "group",
          id: `g${i}`,
          name: `Group ${i}`,
          visible: true,
          collapsed: collapsedFlags[i % collapsedFlags.length],
          children: [],
        }),
      );
      const roots: LayerTreeNode[] = [];
      // Place groups (only into earlier groups or root so construction is guaranteed acyclic)
      groups.forEach((g, idx) => {
        const pick = placements[idx % placements.length] % (idx + 1);
        if (pick === 0) roots.push(g);
        else groups[pick - 1].children.push(g);
      });
      // Place layers into root or any group
      for (let i = 0; i < layerCount; i++) {
        const leaf: LayerTreeNode = { kind: "layer", id: `l${i}` };
        const pick =
          placements[(groupCount + i) % placements.length] % (groupCount + 1);
        if (pick === 0) roots.push(leaf);
        else groups[pick - 1].children.push(leaf);
      }
      return roots;
    });

  it("∀(tree, srcId, dstId, pos): acyclic, exact leaf permutation, self/descendant rejected, inside expands group", () => {
    const posArb = fc.constantFrom<DropPosition>("before", "after", "inside");

    fc.assert(
      fc.property(
        randomTreeArb,
        fc.nat(),
        fc.nat(),
        posArb,
        (tree, srcSeed, dstSeed, pos) => {
          const snapshotBefore = structuredClone(tree);
          const allNodes = collectAllNodes(tree);
          const origLeaves = collectLeaves(tree).sort();

          const src = allNodes[srcSeed % allNodes.length];
          const dst = allNodes[dstSeed % allNodes.length];

          const invalidSelfOrDescendant =
            src.id === dst.id || isDescendant(tree, src.id, dst.id);
          const invalidInsideNonGroup =
            pos === "inside" && dst.kind !== "group";

          if (invalidSelfOrDescendant || invalidInsideNonGroup) {
            expect(() => moveTreeNode(tree, src.id, dst.id, pos)).toThrow();
            expect(tree).toEqual(snapshotBefore);
            return;
          }

          const moved = moveTreeNode(tree, src.id, dst.id, pos);
          expect(isAcyclicAndUnique(moved)).toBe(true);
          expect(collectLeaves(moved).sort()).toEqual(origLeaves);
          expect(collectAllNodes(moved).map((n) => n.id).sort()).toEqual(
            allNodes.map((n) => n.id).sort(),
          );
          if (pos === "inside" && dst.kind === "group") {
            const targetGroup = findGroup(moved, dst.id);
            expect(targetGroup?.collapsed).toBe(false);
          }
          expect(tree).toEqual(snapshotBefore);
        },
      ),
      { seed: SEED, numRuns: 100 },
    );
  });
});

describe("PBT 6: Workspace close-layer + snapshot/restore state machine (b2b62d8/5691609)", () => {
  type Op =
    | { kind: "add" }
    | { kind: "startEdit"; idx: number }
    | { kind: "editFeature"; idx: number; val: number }
    | { kind: "close"; idx: number };

  const opArb: fc.Arbitrary<Op> = fc.oneof(
    fc.constant<Op>({ kind: "add" }),
    fc.integer({ min: 0, max: 10 }).map((idx): Op => ({ kind: "startEdit", idx })),
    fc
      .tuple(fc.integer({ min: 0, max: 10 }), fc.integer({ min: 0, max: 999 }))
      .map(([idx, val]): Op => ({ kind: "editFeature", idx, val })),
    fc.integer({ min: 0, max: 10 }).map((idx): Op => ({ kind: "close", idx })),
  );

  it("removing active/edited layers never leaves a dangling session.layerId in restored snapshots", () => {
    fc.assert(
      fc.property(fc.array(opArb, { minLength: 1, maxLength: 20 }), (ops) => {
        let seq = 0;
        let layers: DocumentLayer[] = [];
        let tree: LayerTreeNode[] = [];
        let session: WorkspaceEditSession | undefined;

        const addOne = () => {
          seq += 1;
          const layer = makeLayer(
            `layer_${seq}.geojson`,
            [
              {
                id: `f_${seq}`,
                geometry: { type: "Point", coordinates: [114, 30] },
                properties: { v: seq },
              },
            ],
            "geojson",
          );
          layers = [...layers, layer];
          tree = reconcileTree(
            tree,
            layers.map((l) => l.id),
          );
        };

        addOne();

        for (const op of ops) {
          if (op.kind === "add") {
            addOne();
          } else if (op.kind === "startEdit" && layers.length > 0) {
            const target = layers[op.idx % layers.length];
            session = {
              layerId: target.id,
              selectedId: target.features[0]?.id,
              tool: "select",
              snapping: false,
            };
          } else if (op.kind === "editFeature" && layers.length > 0) {
            const target = layers[op.idx % layers.length];
            layers = layers.map((l) =>
              l.id === target.id
                ? {
                    ...l,
                    dirty: true,
                    features: l.features.map((f) => ({
                      ...f,
                      properties: { ...f.properties, v: op.val },
                    })),
                  }
                : l,
            );
          } else if (op.kind === "close" && layers.length > 0) {
            const target = layers[op.idx % layers.length];
            const omitSession = session?.layerId === target.id;
            layers = layers.filter((l) => l.id !== target.id);
            tree = reconcileTree(
              tree,
              layers.map((l) => l.id),
            );
            if (omitSession) {
              session = undefined;
            }
          }

          const raw = snapshotWorkspace(layers, tree, session);
          const restored = restoreWorkspace(raw);
          expect(restored.layers).toHaveLength(layers.length);
          if (restored.session) {
            expect(
              restored.layers.some((l) => l.id === restored.session?.layerId),
            ).toBe(true);
          }
        }
      }),
      { seed: SEED, numRuns: 50 },
    );
  });
});

describe("PBT 7: mcpUiBridge prototype safety & concurrent-safe patch undo (f3b3aab + INV-5.3)", () => {
  it("prototype pollution keys always throw and never mutate Object.prototype", () => {
    const badKeyArb = fc.constantFrom("__proto__", "constructor", "prototype");

    fc.assert(
      fc.property(badKeyArb, safeScalarValueArb, (badKey, value) => {
        const layer = makeLayer(
          "safe.geojson",
          [
            {
              id: "f1",
              geometry: { type: "Point", coordinates: [114, 30] },
              properties: { name: "ok" },
            },
          ],
          "geojson",
          { fieldNames: ["name"] },
        );

        const setObj: Record<string, unknown> = {};
        Object.defineProperty(setObj, badKey, {
          value,
          enumerable: true,
          configurable: true,
          writable: true,
        });

        expect(() =>
          applyFeatureAttributeUpdates(layer, [
            { featureId: "f1", set: setObj },
          ]),
        ).toThrow();

        expect(() =>
          applyFeatureAttributeUpdates(layer, [
            { featureId: "f1", unset: [badKey] },
          ]),
        ).toThrow();

        expect(Object.prototype).not.toHaveProperty("polluted");
        expect(Object.keys(Object.prototype)).toHaveLength(0);
      }),
      { seed: SEED, numRuns: 100 },
    );
  });

  it("attribute update + concurrent user edit on another feature + revertFeatureAttributePatch preserves user edit & restores AI feature", () => {
    const featurePairArb = fc.tuple(
      pointFeatureArb("f-ai"),
      pointFeatureArb("f-user"),
      fc.dictionary(safeFieldNameArb, safeScalarValueArb, {
        minKeys: 1,
        maxKeys: 3,
      }),
      safeFieldNameArb,
      safeScalarValueArb,
    );

    fc.assert(
      fc.property(
        featurePairArb,
        ([fAi, fUser, aiSet, userField, userVal]) => {
          const origAiProps = structuredClone(fAi.properties);
          const initialFields = [
            ...new Set([
              ...Object.keys(fAi.properties),
              ...Object.keys(fUser.properties),
            ]),
          ];
          const layer = makeLayer("parcels", [fAi, fUser], "geojson", {
            fieldNames: initialFields,
          });

          // 1. AI updates only f-ai
          const applied = applyFeatureAttributeUpdates(layer, [
            { featureId: "f-ai", set: aiSet },
          ]);

          // 2. Concurrent user edit on f-user (sets userField = userVal)
          const concurrentUserProps = {
            ...applied.features[1].properties,
            [userField]: userVal,
          };
          const concurrentFeatures: GeoFeature[] = [
            applied.features[0],
            { ...applied.features[1], properties: concurrentUserProps },
          ];
          const concurrentFieldNames = applied.fieldNames.includes(userField)
            ? applied.fieldNames
            : [...applied.fieldNames, userField];

          // 3. Undo AI operation via patch helper
          const reverted = revertFeatureAttributePatch(
            concurrentFeatures,
            concurrentFieldNames,
            applied.patchRecords,
            applied.addedFields,
          );

          const revertedAi = reverted.features.find((f) => f.id === "f-ai")!;
          const revertedUser = reverted.features.find(
            (f) => f.id === "f-user",
          )!;

          // AI-touched feature is restored exactly
          expect(revertedAi.properties).toEqual(origAiProps);
          // Concurrent user edit on the other feature is 100% preserved
          expect(revertedUser.properties).toEqual(concurrentUserProps);
          // User-added field is never dropped from fieldNames
          expect(reverted.fieldNames).toContain(userField);
          // Every key on any surviving feature appears in fieldNames
          for (const f of reverted.features) {
            for (const key of Object.keys(f.properties)) {
              expect(reverted.fieldNames).toContain(key);
            }
          }
          // No duplicate field names
          expect(new Set(reverted.fieldNames).size).toBe(
            reverted.fieldNames.length,
          );
        },
      ),
      { seed: SEED, numRuns: 100 },
    );
  });

  it("deletion + concurrent edit on surviving feature + revertFeatureDeletionPatch preserves surviving edit & restores deleted features without duplicates", () => {
    const scenarioArb = fc
      .integer({ min: 2, max: 8 })
      .chain((count) =>
        fc.tuple(
          fc.tuple(
            ...Array.from({ length: count }, (_, i) => pointFeatureArb(`f${i}`)),
          ),
          fc.subarray(
            Array.from({ length: count }, (_, i) => `f${i}`),
            { minLength: 1, maxLength: count - 1 },
          ),
          safeFieldNameArb,
          safeScalarValueArb,
        ),
      );

    fc.assert(
      fc.property(
        scenarioArb,
        ([features, toDelete, editField, editValue]) => {
          const origById = new Map(
            features.map((f) => [f.id, structuredClone(f)]),
          );
          const layer = makeLayer("parcels", features, "geojson");

          // 1. AI deletes a non-empty strict subset of features
          const deleted = applyFeatureDeletions(layer, toDelete);
          expect(deleted.deletedCount).toBe(toDelete.length);
          expect(deleted.features.length).toBe(features.length - toDelete.length);

          // 2. Concurrent user edits the first surviving feature
          const survivingId = deleted.features[0].id;
          const editedSurvivingProps = {
            ...deleted.features[0].properties,
            [editField]: editValue,
          };
          const concurrentFeatures = deleted.features.map((f) =>
            f.id === survivingId
              ? { ...f, properties: editedSurvivingProps }
              : f,
          );

          // 3. Undo AI deletion via patch helper (even with duplicate records)
          const reverted = revertFeatureDeletionPatch(concurrentFeatures, [
            ...deleted.deletedFeatures,
            ...deleted.deletedFeatures,
          ]);

          // All original IDs present, no duplicates
          const revertedIds = reverted.map((f) => f.id);
          expect(new Set(revertedIds).size).toBe(revertedIds.length);
          expect(revertedIds).toEqual(features.map((f) => f.id));

          // Surviving feature preserves concurrent user edit 100%
          const restoredSurviving = reverted.find((f) => f.id === survivingId)!;
          expect(restoredSurviving.properties).toEqual(editedSurvivingProps);

          // Deleted features are restored accurately
          for (const delId of toDelete) {
            const restoredDel = reverted.find((f) => f.id === delId)!;
            expect(restoredDel).toEqual(origById.get(delId));
          }
        },
      ),
      { seed: SEED, numRuns: 100 },
    );
  });
});
