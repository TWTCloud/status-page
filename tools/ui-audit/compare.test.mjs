import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { crc32, deflateSync, inflateSync } from "node:zlib";
import { compareCaptures } from "./compare.mjs";

const run = promisify(execFile);
const baseSha = "a".repeat(40);
const headSha = "b".repeat(40);
const now = "2026-12-19T12:00:00Z";

function chunk(type, data) {
  const content = Buffer.concat([Buffer.from(type), data]);
  const framed = Buffer.alloc(data.length + 12);
  framed.writeUInt32BE(data.length);
  content.copy(framed, 4);
  framed.writeUInt32BE(crc32(content), framed.length - 4);
  return framed;
}

function image(width, { height = 5, alpha = false, filtered = false, changedPixel } = {}) {
  const channels = alpha ? 4 : 3;
  const stride = width * channels;
  const source = Buffer.alloc(height * stride);
  for (let pixel = 0; pixel < width * height; pixel++) {
    source[pixel * channels] = pixel % 113;
    source[pixel * channels + 1] = (pixel * 5) % 161;
    source[pixel * channels + 2] = 90;
    if (alpha) source[pixel * channels + 3] = 255;
  }
  if (changedPixel !== undefined) source[changedPixel * channels + 2]++;

  const rows = Buffer.alloc(height * (stride + 1));
  for (let y = 0; y < height; y++) {
    const filter = filtered ? y % 5 : 0;
    rows[y * (stride + 1)] = filter;
    for (let x = 0; x < stride; x++) {
      const read = (col, row) => col >= 0 && row >= 0 ? source[row * stride + col] : 0;
      const left = read(x - channels, y);
      const above = read(x, y - 1);
      const diagonal = read(x - channels, y - 1);
      const [paeth] = [left, above, diagonal]
        .sort((a, b) => Math.abs(left + above - diagonal - a) - Math.abs(left + above - diagonal - b));
      const subtract = [0, left, above, Math.floor((left + above) / 2), paeth][filter];
      rows[y * (stride + 1) + x + 1] = read(x, y) - subtract;
    }
  }

  const header = Buffer.alloc(13);
  header.writeUInt32BE(width);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = alpha ? 6 : 2;
  const compressed = deflateSync(rows);
  const split = Math.floor(compressed.length / 2);
  return Buffer.concat([
    Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", header),
    chunk("IDAT", compressed.subarray(0, split)), chunk("IDAT", compressed.subarray(split)),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

async function matrix(output, ids = ["monitors"], options = () => ({}), browser = "159.0.8154.112") {
  await mkdir(join(output, "screens"), { recursive: true });
  const captures = [];
  for (const id of ids) {
    for (const [width, viewportHeight] of [[390, 844], [1440, 900]]) {
      for (const theme of ["light", "dark"]) {
        const appearance = options(id, width, theme);
        const file = `screens/${id}-${width}-${theme}.png`;
        await writeFile(join(output, file), image(width, appearance));
        captures.push({ id, width, height: appearance.height ?? 5, viewportHeight, theme, file, status: 200 });
      }
    }
  }
  await writeFile(join(output, "manifest.json"), JSON.stringify({ version: 1, now, browser, captures }));
}

async function workspace(t) {
  const output = await mkdtemp(join(tmpdir(), "ui-diff-test-"));
  t.after(() => rm(output, { recursive: true, force: true }));
  return { output, base: join(output, "base"), head: join(output, "head"), baseSha, headSha };
}

test("independent captures of one SHA have zero differences with different PNG encodings", async t => {
  const paths = await workspace(t);
  await Promise.all([matrix(paths.base), matrix(paths.head, ["monitors"], () => ({ alpha: true, filtered: true }))]);

  const report = await compareCaptures({ ...paths, headSha: baseSha, reportName: "determinism" });
  assert.equal(report.ok, true);
  assert.equal(report.compared, 4);
  assert.equal(report.changed, 0);
  assert.deepEqual(await readdir(join(paths.output, "determinism-diff")), []);
  assert.match(await readFile(join(paths.output, "determinism.md"), "utf8"), /0 captures changed/);
});

test("an undeclared change fails the CLI and still produces a linked one-pixel diff", async t => {
  const paths = await workspace(t);
  await Promise.all([matrix(paths.base), matrix(paths.head, ["monitors"], (_id, width, theme) =>
    width === 390 && theme === "light" ? { changedPixel: width * 5 - 1 } : {})]);

  await assert.rejects(run(process.execPath, [fileURLToPath(new URL("./compare.mjs", import.meta.url)),
    "--base", paths.base, "--head", paths.head, "--output", paths.output, "--base-sha", baseSha, "--head-sha", headSha,
  ]), error => error.code === 1 && /Outside declared UI scope: monitors/.test(error.stderr));

  const report = JSON.parse(await readFile(join(paths.output, "report.json"), "utf8"));
  assert.equal(report.ok, false);
  assert.equal(report.changed, 1);
  assert.deepEqual(report.undeclared, ["monitors"]);
  assert.equal(report.screens[0].variants[0].changedPixels, 1);
  const markdown = await readFile(join(paths.output, "report.md"), "utf8");
  assert.match(markdown, /\[before\]\(base\/screens\/monitors-390-light\.png\)/);
  assert.match(markdown, /\[after\]\(head\/screens\/monitors-390-light\.png\)/);
  assert.match(markdown, /\[diff\]\(diff\/monitors-390-light\.png\)/);
  const diff = await readFile(join(paths.output, "diff/monitors-390-light.png"));
  const diffRows = inflateSync(diff.subarray(41, 41 + diff.readUInt32BE(33)));
  assert.deepEqual([...diffRows.subarray(-3)], [197, 35, 102]);
});

test("a declared change can add or remove a screen and extend another screen", async t => {
  const paths = await workspace(t);
  await Promise.all([
    matrix(paths.base, ["monitors", "old-screen"]),
    matrix(paths.head, ["monitors", "new-screen"], id => id === "monitors" ? { height: 6 } : {}),
  ]);
  const prBody = join(paths.output, "body.md");
  await writeFile(prBody, "## UI diff scope\r\n\r\n```ui-diff\r\nmonitors, new-screen, old-screen | Update fixture layout.\r\n```\r\n");
  const report = await compareCaptures({ ...paths, prBody });
  assert.equal(report.ok, true);
  assert.equal(report.changed, 12);
  assert.deepEqual(report.undeclared, []);
  assert.equal(report.screens[0].explanation, "Update fixture layout.");
  assert.equal(report.screens[0].variants[0].changedPixels, 390);
  assert.equal(report.screens[1].variants[0].kind, "added");
  assert.equal(report.screens[2].variants[0].kind, "removed");
});

test("a declared change still fails when comparing independent captures of the same SHA", async t => {
  const paths = await workspace(t);
  await Promise.all([matrix(paths.base), matrix(paths.head, ["monitors"], () => ({ changedPixel: 0 }))]);
  const prBody = join(paths.output, "body.md");
  await writeFile(prBody, "```ui-diff\nmonitors | A new header.\n```\n");
  const report = await compareCaptures({ ...paths, headSha: baseSha, prBody });
  assert.equal(report.ok, false);
  assert.match(report.errors[0], /same commit must have zero changed pixels/);
});

test("malformed, unknown and duplicate scope entries fail even when the screenshots match", async t => {
  const paths = await workspace(t);
  await Promise.all([matrix(paths.base), matrix(paths.head)]);
  const prBody = join(paths.output, "body.md");
  const invalid = [
    ["unknown", "```ui-diff\nmissing | Wrong screen.\n```", /Unknown screen/],
    ["duplicate", "```ui-diff\nmonitors, monitors | Duplicate.\n```", /Duplicate screen/],
    ["malformed", "```ui-diff\nmonitors |\n```", /explanation/],
    ["unclosed", "```ui-diff\nmonitors | Reason.", /closed ui-diff code block/],
  ];
  for (const [reportName, body, expected] of invalid) {
    await writeFile(prBody, body);
    const report = await compareCaptures({ ...paths, reportName, prBody });
    assert.equal(report.ok, false);
    assert.equal(report.changed, 0);
    assert.match(report.errors[0], expected);
  }
});

test("a missing viewport or theme fails coverage even if the existing variants match", async t => {
  const paths = await workspace(t);
  await Promise.all([matrix(paths.base), matrix(paths.head)]);
  const manifestPath = join(paths.head, "manifest.json");
  const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
  const removed = manifest.captures.pop();
  await rm(join(paths.head, removed.file));
  await writeFile(manifestPath, JSON.stringify(manifest));

  const report = await compareCaptures(paths);
  assert.equal(report.ok, false);
  assert.match(report.errors[0], /Incomplete matrix for monitors .*1440-dark/);
});
