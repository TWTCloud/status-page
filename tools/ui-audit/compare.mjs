import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { join, relative, resolve, sep } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";
import { crc32, deflateSync, inflateSync } from "node:zlib";

const slug = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const viewports = new Map([[390, 844], [1440, 900]]);
const themes = ["light", "dark"];
const variants = [...viewports.keys()].flatMap(width => themes.map(theme => `${width}-${theme}`));
const pngSignature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

function parseScope(body, screenIds) {
  const lines = body.split(/\r?\n/).map(line => line.trim());
  const openings = lines.flatMap((line, index) => /^```ui-diff\b/.test(line) ? [index] : []);
  const scope = new Map();
  if (openings.length === 0) return scope;

  const [start] = openings;
  const end = lines.indexOf("```", start + 1);
  if (openings.length !== 1 || lines[start] !== "```ui-diff" || end === -1) {
    throw new Error("Declare the scope in one closed ui-diff code block.");
  }
  for (const [index, line] of lines.slice(start + 1, end).entries()) {
    if (!line) continue;
    const split = line.indexOf("|");
    const explanation = line.slice(split + 1).trim();
    if (split < 1 || !explanation) {
      throw new Error(`Use "screen-id | explanation" on PR body line ${start + index + 2}.`);
    }
    for (const id of line.slice(0, split).split(",").map(value => value.trim())) {
      if (!screenIds.has(id)) throw new Error(`Unknown screen in UI scope: ${JSON.stringify(id)}.`);
      if (scope.has(id)) throw new Error(`Duplicate screen in UI scope: ${id}.`);
      scope.set(id, explanation);
    }
  }
  return scope;
}

async function loadMatrix(directory) {
  const manifest = JSON.parse(await readFile(join(directory, "manifest.json"), "utf8"));
  if (manifest.version !== 1 || typeof manifest.browser !== "string" || !/^\d+\.\d+\.\d+\.\d+$/.test(manifest.browser) ||
      typeof manifest.now !== "string" || !Number.isFinite(Date.parse(manifest.now)) ||
      !Array.isArray(manifest.captures) || !manifest.captures.length) {
    throw new Error(`Invalid capture manifest in ${directory}.`);
  }

  const files = new Set((await readdir(join(directory, "screens"), { withFileTypes: true }))
    .filter(entry => entry.isFile()).map(entry => `screens/${entry.name}`));
  const screens = new Map();
  for (const capture of manifest.captures) {
    const { id, width, viewportHeight, height, theme, file } = capture;
    const variant = `${width}-${theme}`;
    if (typeof id !== "string" || !slug.test(id) || !viewports.has(width) ||
        viewportHeight !== viewports.get(width) || !themes.includes(theme) ||
        !Number.isInteger(height) || height < 1 || height > 32767 ||
        file !== `screens/${id}-${variant}.png` || !files.delete(file)) {
      throw new Error(`Invalid, missing or duplicate capture ${JSON.stringify(file)} in ${directory}.`);
    }
    if (!screens.has(id)) screens.set(id, new Map());
    screens.get(id).set(variant, { file: join(directory, file), width, height });
  }
  if (files.size) throw new Error(`Unlisted files in ${directory}/screens: ${[...files].join(", ")}.`);
  for (const [id, screen] of screens) {
    const missing = variants.filter(variant => !screen.has(variant));
    if (missing.length) throw new Error(`Incomplete matrix for ${id} in ${directory}: ${missing.join(", ")}.`);
  }
  return { browser: manifest.browser, now: manifest.now, screens };
}

function pngChannels(data, { file, width, height }) {
  // Headless Chromium writes 8-bit RGB or RGBA without interlacing.
  if (data.length < 45 || !data.subarray(0, 8).equals(pngSignature) || data.readUInt32BE(8) !== 13 ||
      data.toString("ascii", 12, 16) !== "IHDR" || data.readUInt32BE(16) !== width ||
      data.readUInt32BE(20) !== height || data[24] !== 8 || ![2, 6].includes(data[25]) ||
      data[26] !== 0 || data[27] !== 0 || data[28] !== 0 ||
      data.readUInt32BE(29) !== crc32(data.subarray(12, 29)) ||
      data.toString("ascii", data.length - 8, data.length - 4) !== "IEND") {
    throw new Error(`Invalid or unsupported Chromium PNG: ${file}.`);
  }
  return data[25] === 6 ? 4 : 3;
}

function paeth(left, above, diagonal) {
  const estimate = left + above - diagonal;
  const fromLeft = Math.abs(estimate - left);
  const fromAbove = Math.abs(estimate - above);
  const fromDiagonal = Math.abs(estimate - diagonal);
  if (fromLeft <= fromAbove && fromLeft <= fromDiagonal) return left;
  return fromAbove <= fromDiagonal ? above : diagonal;
}

function decodePng(data, { file, width, height }, channels) {
  const chunks = [];
  let end = false;
  for (let offset = 8; offset + 12 <= data.length;) {
    const size = data.readUInt32BE(offset);
    const type = data.toString("ascii", offset + 4, offset + 8);
    const stop = offset + 8 + size;
    if (stop + 4 > data.length || data.readUInt32BE(stop) !== crc32(data.subarray(offset + 4, stop))) {
      throw new Error(`Invalid PNG chunk in ${file}.`);
    }
    if (type === "IDAT") chunks.push(data.subarray(offset + 8, stop));
    if (type === "IEND") {
      end = size === 0 && stop + 4 === data.length;
      break;
    }
    offset = stop + 4;
  }
  if (!end || chunks.length === 0) throw new Error(`Incomplete PNG: ${file}.`);

  const stride = width * channels;
  const length = height * (stride + 1);
  const filtered = inflateSync(Buffer.concat(chunks), { maxOutputLength: length });
  if (filtered.length !== length) throw new Error(`Incorrect PNG image length in ${file}.`);
  const pixels = Buffer.allocUnsafe(height * stride);
  for (let y = 0; y < height; y++) {
    const row = y * stride;
    const start = y * (stride + 1);
    const filter = filtered[start];
    if (filter === 0) {
      filtered.copy(pixels, row, start + 1, start + 1 + stride);
      continue;
    }
    if (filter > 4) throw new Error(`Invalid PNG row filter in ${file}.`);
    for (let x = 0; x < stride; x++) {
      const left = x >= channels ? pixels[row + x - channels] : 0;
      const above = y > 0 ? pixels[row - stride + x] : 0;
      const diagonal = y > 0 && x >= channels ? pixels[row - stride + x - channels] : 0;
      let predictor = 0;
      switch (filter) {
        case 1: predictor = left; break;
        case 2: predictor = above; break;
        case 3: predictor = (left + above) >>> 1; break;
        case 4: predictor = paeth(left, above, diagonal); break;
      }
      pixels[row + x] = filtered[start + 1 + x] + predictor;
    }
  }
  return pixels;
}

function pngChunk(type, payload) {
  const chunk = Buffer.allocUnsafe(12 + payload.length);
  chunk.writeUInt32BE(payload.length, 0);
  chunk.write(type, 4, "ascii");
  payload.copy(chunk, 8);
  chunk.writeUInt32BE(crc32(chunk.subarray(4, -4)), chunk.length - 4);
  return chunk;
}

function encodeDiff(width, height, rows) {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  return Buffer.concat([
    pngSignature, pngChunk("IHDR", header), pngChunk("IDAT", deflateSync(rows, { level: 3 })),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

function comparePixels(before, beforeChannels, after, afterChannels, width, height) {
  const shared = Math.min(before.length / beforeChannels, after.length / afterChannels);
  const rows = Buffer.alloc(height * (width * 3 + 1));
  let changedPixels = 0;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const pixel = y * width + x;
      const a = pixel * beforeChannels;
      const b = pixel * afterChannels;
      const offset = pixel * 3 + y + 1;
      if (pixel >= shared || before[a] !== after[b] || before[a + 1] !== after[b + 1] ||
          before[a + 2] !== after[b + 2] || (beforeChannels === 4 ? before[a + 3] : 255) !==
          (afterChannels === 4 ? after[b + 3] : 255)) {
        changedPixels++;
        rows[offset] = 197;
        rows[offset + 1] = 35;
        rows[offset + 2] = 102;
      } else {
        // Keep unchanged content just visible so the magenta differences have context.
        const shade = 192 + Math.round((after[b] + after[b + 1] + after[b + 2]) / 12);
        rows[offset] = shade;
        rows[offset + 1] = shade;
        rows[offset + 2] = shade;
      }
    }
  }
  return { changedPixels, rows };
}

function linkPath(output, file) {
  return relative(output, file).split(sep).map(encodeURIComponent).join("/");
}

async function compareVariant(before, after, output, diffDir, filename) {
  const base = before && { ...before, file: linkPath(output, before.file) };
  const head = after && { ...after, file: linkPath(output, after.file) };
  const width = (after ?? before).width;
  const height = Math.max(before?.height ?? 0, after?.height ?? 0);
  const totalPixels = width * height;
  const compared = { base, head, changedPixels: 0, totalPixels, kind: "unchanged" };

  const [beforeData, afterData] = await Promise.all([
    before ? readFile(before.file) : Buffer.alloc(0), after ? readFile(after.file) : Buffer.alloc(0),
  ]);
  const beforeChannels = before ? pngChannels(beforeData, before) : 3;
  const afterChannels = after ? pngChannels(afterData, after) : 3;
  if (beforeData.equals(afterData)) return compared;

  const beforePixels = before ? decodePng(beforeData, before, beforeChannels) : beforeData;
  const afterPixels = after ? decodePng(afterData, after, afterChannels) : afterData;
  const { changedPixels, rows } = comparePixels(beforePixels, beforeChannels, afterPixels, afterChannels, width, height);
  if (!changedPixels) return compared;

  const file = join(diffDir, filename);
  await writeFile(file, encodeDiff(width, height, rows), { flag: "wx" });
  return { ...compared, changedPixels, diff: linkPath(output, file), kind: before ? (after ? "changed" : "removed") : "added" };
}

function escapeCell(text) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll("|", "\\|");
}

function reportMarkdown(report) {
  const lines = [
    "# UI comparison", "", `- Base commit \`${report.baseSha}\``, `- Head commit \`${report.headSha}\``,
  ];
  if (report.browser) lines.push(`- Chromium \`${report.browser}\``, `- Frozen time \`${report.now}\``);
  lines.push("", `Compared ${report.compared} captures across ${report.screens.length} screens. ` +
    `${report.changed} captures changed. ${report.undeclared.length} changed screens have no declared explanation.`, "");
  if (report.errors.length) lines.push("## Errors", "", ...report.errors.map(error => `- ${escapeCell(error)}`), "");
  const changed = report.screens.filter(screen => screen.changed);
  if (!changed.length) return lines.join("\n");

  lines.push("| Screen | Width and theme | Change | Captures | Declared explanation |",
    "| --- | --- | --- | --- | --- |");
  for (const screen of changed) {
    for (const variant of screen.variants.filter(entry => entry.changedPixels > 0)) {
      const percent = (100 * variant.changedPixels / variant.totalPixels).toFixed(2);
      const links = [];
      if (variant.base) links.push(`[before](${variant.base.file})`);
      if (variant.head) links.push(`[after](${variant.head.file})`);
      links.push(`[diff](${variant.diff})`);
      lines.push(`| \`${screen.id}\` | ${variant.name.replace("-", " ")} | ${variant.kind}, ` +
        `${variant.changedPixels} pixels (${percent}%) | ${links.join(" · ")} | ` +
        `${screen.explanation ? escapeCell(screen.explanation) : "**Outside declared scope**"} |`);
    }
  }
  return [...lines, ""].join("\n");
}

export async function compareCaptures({ base, head, output, baseSha, headSha, prBody, reportName = "report" }) {
  if (![baseSha, headSha].every(sha => /^[0-9a-f]{40}$/.test(sha)) || !slug.test(reportName)) {
    throw new Error("Use full Git commit SHAs and a lowercase filename for the report.");
  }
  const diffDir = join(output, reportName === "report" ? "diff" : `${reportName}-diff`);
  await mkdir(output, { recursive: true });
  await mkdir(diffDir);
  const report = { baseSha, headSha, compared: 0, changed: 0, undeclared: [], errors: [], screens: [] };
  try {
    const [before, after] = await Promise.all([loadMatrix(base), loadMatrix(head)]);
    if (before.browser !== after.browser || before.now !== after.now) {
      throw new Error("The captures used different browser versions or frozen times.");
    }
    report.browser = before.browser;
    report.now = before.now;

    const ids = new Set([...before.screens.keys(), ...after.screens.keys()]);
    let scope = new Map();
    try {
      scope = parseScope(prBody ? await readFile(prBody, "utf8") : "", ids);
    } catch (error) {
      report.errors.push(error.message);
    }
    for (const id of [...ids].sort()) {
      const screen = { id, explanation: scope.get(id), changed: false, variants: [] };
      report.screens.push(screen);
      for (const name of variants) {
        const result = await compareVariant(before.screens.get(id)?.get(name), after.screens.get(id)?.get(name),
          output, diffDir, `${id}-${name}.png`);
        screen.variants.push({ name, ...result });
        report.compared++;
        if (result.changedPixels) {
          screen.changed = true;
          report.changed++;
        }
      }
    }
  } catch (error) {
    report.errors.push(error.message);
  }

  report.undeclared = report.screens.filter(screen => screen.changed && !screen.explanation).map(screen => screen.id);
  if (baseSha === headSha && report.changed) {
    report.errors.push("Independent captures of the same commit must have zero changed pixels.");
  }
  report.ok = !report.errors.length && !report.undeclared.length;
  await Promise.all([
    writeFile(join(output, `${reportName}.json`), `${JSON.stringify(report, null, 2)}\n`, { flag: "wx" }),
    writeFile(join(output, `${reportName}.md`), reportMarkdown(report), { flag: "wx" }),
  ]);
  return report;
}

async function main() {
  const { values } = parseArgs({ options: {
    base: { type: "string" }, head: { type: "string" }, output: { type: "string" },
    "base-sha": { type: "string" }, "head-sha": { type: "string" }, "pr-body": { type: "string" },
    "report-name": { type: "string" }, help: { type: "boolean" },
  } });
  if (values.help) {
    console.log("Usage: node tools/ui-audit/compare.mjs --base <captures> --head <captures> --output <directory>\n" +
      "       --base-sha <sha> --head-sha <sha> [--pr-body <file>] [--report-name <name>]");
    return;
  }
  for (const key of ["base", "head", "output", "base-sha", "head-sha"]) {
    if (!values[key]) throw new Error(`Missing --${key}.`);
  }
  const report = await compareCaptures({
    base: values.base, head: values.head, output: values.output, baseSha: values["base-sha"],
    headSha: values["head-sha"], prBody: values["pr-body"], reportName: values["report-name"],
  });
  console.log(`Compared ${report.compared} captures. ${report.changed} changed.`);
  for (const error of report.errors) console.error(error);
  if (report.undeclared.length) console.error(`Outside declared UI scope: ${report.undeclared.join(", ")}.`);
  if (!report.ok) process.exitCode = 1;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await main().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
