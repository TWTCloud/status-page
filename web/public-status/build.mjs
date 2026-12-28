/** Writes `dist/`: the page, its script, its style and the licences of what they contain. */
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import tailwind from "@tailwindcss/vite";
import { build } from "vite";

const at = (...path) => resolve(import.meta.dirname, ...path);
execFileSync(process.execPath, [at("extract.mjs")], { stdio: "inherit" });

// The oldest that Tailwind supports. A status page is read from old phones too: the colours cannot rely on `light-dark()`.
const browsers = ["chrome111", "safari16.4", "firefox128"];
async function bundle(entry, server) {
  const { output } = await build({
    root: at(), configFile: false, logLevel: "warn", publicDir: false,
    plugins: server ? [] : [tailwind()],
    ssr: { noExternal: true },
    build: {
      write: false, ssr: server, minify: !server, modulePreload: false, target: server ? "esnext" : browsers, cssTarget: browsers,
      rollupOptions: {
        input: at(entry),
        external: server ? [] : [/^\/public-status\//],
        output: { entryFileNames: "status.js", assetFileNames: "status[extname]", codeSplitting: false },
      },
    },
  });
  return output;
}
const contentOf = (output, name) => {
  const file = output.find(({ fileName }) => fileName === name);
  return String(file.type === "chunk" ? file.code : file.source);
};

const dist = at("dist");
rmSync(dist, { recursive: true, force: true });
mkdirSync(dist);
const server = resolve(dist, "shell.mjs");
writeFileSync(server, contentOf(await bundle("src/shell.tsx", true), "status.js"));
const { shell } = await import(pathToFileURL(server).href);
rmSync(server);

const placeholder = /(?<=<div id="page">)<p>.*<\/p>/;
const template = readFileSync(at("index.html"), "utf8");
if (!placeholder.test(template)) throw new Error("index.html has no place for the page");
const page = shell();
// The CSP refuses them, and the page would shift once its script sets them.
if (/ style="/.test(page)) throw new Error("The page as it is served has a style attribute");

const output = await bundle("src/status.tsx", false);
writeFileSync(resolve(dist, "index.html"), template.replace(placeholder, () => page));
writeFileSync(resolve(dist, "status.js"), contentOf(output, "status.js"));
const style = contentOf(output, "status.css");
if (style.includes("light-dark(")) throw new Error("The style still has light-dark(), which browsers before 2024 lack");
writeFileSync(resolve(dist, "status.css"), style);

// For packaging/third-party-notices.py. The page has the code of Preact, the classes and theme of
// Kumo, the drawings of Phosphor and the base styles of Tailwind. The other packages only build it.
const licenses = ["preact", "@cloudflare/kumo", "@phosphor-icons/react", "tailwindcss"].map((name) => {
  const directory = at("node_modules", name);
  const { version, license } = JSON.parse(readFileSync(resolve(directory, "package.json"), "utf8"));
  const files = readdirSync(directory).filter((file) => /^(licen[cs]e|notice|copying)/i.test(file)).sort();
  if (!files.length) throw new Error(`${name} has no licence file`);
  return { name, version, license, texts: files.map((file) => readFileSync(resolve(directory, file), "utf8")) };
});
writeFileSync(resolve(dist, "licenses.json"), JSON.stringify(licenses));
