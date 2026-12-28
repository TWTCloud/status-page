// Lists the licences of what the built console contains, for packaging/third-party-notices.py.
// Kumo ships other libraries already bundled, which Vite's own list misses: every production
// package counts. Tailwind is a build tool, but its base styles end up in the stylesheet.
import { readdirSync, readFileSync, writeFileSync } from "node:fs";

const { packages } = JSON.parse(readFileSync("package-lock.json", "utf8"));
const licenses = Object.entries(packages)
  .filter(([path, { dev }]) => path === "node_modules/tailwindcss" || (path && !dev))
  .map(([path, { version, license }]) => {
    const files = readdirSync(path).filter((name) => /^(licen[cs]e|notice|copying)/i.test(name)).sort();
    if (!files.length) throw new Error(`${path} has no licence file`);
    return {
      name: path.split("node_modules/").at(-1),
      version,
      license,
      texts: files.map((name) => readFileSync(`${path}/${name}`, "utf8")),
    };
  });
writeFileSync("dist/licenses.json", JSON.stringify(licenses));
