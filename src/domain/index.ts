import Papa from "papaparse";
import shp from "shpjs";
import { unzipSync } from "fflate";
import { parseJsonLosslessly as parse } from "../losslessJson";
import { MAX_FILE_BYTES, MAX_DESKTOP_FILE_BYTES, MAX_WEB_FILE_BYTES } from "../fileLimits";
import {
  importCsv,
  inputBytes,
  makeLayer,
  parsedGeoJSON,
  type DocumentLayer,
  type ImportOptions,
  type InputFile,
} from "./core";
export * from "./core";
export async function importFiles(
  files: InputFile[],
  options: ImportOptions = {},
  perFileOptions?: ImportOptions[],
  byteLimit = MAX_FILE_BYTES,
): Promise<DocumentLayer[]> {
  // Worker 没有 Tauri 的 window 注入，预算由主线程传入，仅接受两种既定上限。
  const limit = byteLimit === MAX_DESKTOP_FILE_BYTES ? MAX_DESKTOP_FILE_BYTES : MAX_WEB_FILE_BYTES;
  return importFileBatch(files, options, perFileOptions, limit);
}
async function importFileBatch(
  files: InputFile[],
  options: ImportOptions,
  perFileOptions: ImportOptions[] | undefined,
  byteLimit: number,
): Promise<DocumentLayer[]> {
  if (files.reduce((total, file) => total + file.bytes.length, 0) > byteLimit)
    throw new Error(`单次导入文件总大小不能超过 ${byteLimit / 1024 / 1024} MB。`);
  const layers: DocumentLayer[] = [];
  const decoder = new TextDecoder(options.encoding ?? "utf-8");
  const shpFiles = files.filter((f) => /\.(shp|dbf|prj|cpg)$/i.test(f.name));
  const bases = [
    ...new Set(
      shpFiles
        .filter((f) => /\.shp$/i.test(f.name))
        .map((f) => f.name.replace(/\.shp$/i, "")),
    ),
  ];
  for (const base of bases) {
    const pick = (ext: string) =>
      shpFiles.find(
        (f) => f.name.toLowerCase() === `${base}.${ext}`.toLowerCase(),
      );
    if (!pick("prj")) throw new Error(`${base} 缺少 .prj，不能猜测坐标系`);
    if (!pick("dbf")) throw new Error(`${base} 缺少 .dbf`);
    const result = await shp({
      shp: new Uint8Array(pick("shp")!.bytes).buffer,
      dbf: new Uint8Array(pick("dbf")!.bytes).buffer,
      prj: decoder.decode(inputBytes(pick("prj")!.bytes)),
      cpg: pick("cpg")
        ? decoder.decode(inputBytes(pick("cpg")!.bytes))
        : undefined,
    });
    layers.push(
      makeLayer(base, parsedGeoJSON(result).features, "shp", {
        sourceId: pick("shp")?.sourceId,
        sourcePath: pick("shp")?.sourcePath,
        sourceHash: pick("shp")?.sourceHash,
        originalCrs: decoder.decode(inputBytes(pick("prj")!.bytes)),
        warnings: ["SHP 保存回写来源文件组；字段和几何须符合 Shapefile 格式限制"],
      }),
    );
  }
  for (const [fileIndex, file] of files.entries()) {
    const fileOptions = { ...options, ...perFileOptions?.[fileIndex] };
    const text = () =>
      new TextDecoder(fileOptions.encoding ?? "utf-8").decode(
        inputBytes(file.bytes),
      );
    if (/\.(geojson|json)$/i.test(file.name)) {
      const imported = parsedGeoJSON(parse(text()), fileOptions.crs, fileOptions.geoJsonXYCopy);
      layers.push(
        makeLayer(fileOptions.geoJsonXYCopy ? file.name.replace(/\.(geojson|json)$/i, "-二维副本.geojson") : file.name, imported.features, "geojson", {
          originalCrs: imported.crs,
          sourceId: fileOptions.geoJsonXYCopy ? undefined : file.sourceId,
          sourcePath: fileOptions.geoJsonXYCopy ? undefined : file.sourcePath,
          sourceHash: fileOptions.geoJsonXYCopy ? undefined : file.sourceHash,
          dirty: Boolean(fileOptions.geoJsonXYCopy),
          warnings: ["高精度数值属性以文本保存，导出时保持文本类型", ...(fileOptions.geoJsonXYCopy ? ["已明确选择二维副本；仅载入 X/Y，Z/M 未载入。原文件未修改，保存需另存新文件。"] : [])],
        }),
      );
    }
    else if (/\.csv$/i.test(file.name)) {
      const csvText = text();
      const fields = Papa.parse<string[]>(csvText, { preview: 1 }).data[0] ?? [];
      const find = (names: string[]) =>
        fields.find((f) => names.includes(f.toLowerCase()));
      const config: ImportOptions = {
        ...fileOptions,
        wktColumn:
          fileOptions.geometryMode === "xy"
            ? undefined
            : fileOptions.wktColumn || find(["wkt", "geometry", "geom"]),
        xColumn:
          fileOptions.xColumn || find(["longitude", "lon", "lng", "x", "经度"]),
        yColumn: fileOptions.yColumn || find(["latitude", "lat", "y", "纬度"]),
      };
      layers.push(
        makeLayer(file.name, importCsv(csvText, config), "csv", {
          sourceId: file.sourceId,
          sourcePath: file.sourcePath,
          sourceHash: file.sourceHash,
          csvConfig: config,
          originalCrs: fileOptions.crs ?? "EPSG:4326",
        }),
      );
    } else if (/\.zip$/i.test(file.name)) {
      const bytes = inputBytes(file.bytes);
      let count = 0,
        total = 0;
      const entries = unzipSync(bytes, {
        filter: (entry) => {
          if (
            ++count > 2000 ||
            (total += entry.originalSize) > 200 * 1024 * 1024
          )
            throw new Error("ZIP 超过 2000 个文件或 200 MB 解压限制");
          if (
            entry.name.startsWith("/") ||
            entry.name.split(/[\\/]/).includes("..")
          )
            throw new Error("ZIP 包含不安全路径");
          return /\.(shp|dbf|prj|cpg|shx)$/i.test(entry.name);
        },
      });
      const imported = await importFileBatch(
        Object.entries(entries).map(([name, data]) => ({
          name,
          bytes: data,
        })),
        options,
        undefined,
        200 * 1024 * 1024,
      );
      layers.push(
        ...imported.map((layer) => ({
          ...layer,
          zipMember: layer.name,
          sourceId: file.sourceId,
          sourcePath: file.sourcePath,
          sourceHash: file.sourceHash,
        })),
      );
    } else if (!/\.(shp|dbf|shx|prj|cpg)$/i.test(file.name))
      throw new Error(`不支持文件：${file.name}`);
  }
  if (!layers.length) throw new Error("未找到可导入图层");
  return layers;
}
