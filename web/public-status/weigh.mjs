/** Fails when the page gets too heavy: visitors open it during an outage, often on a phone. */
import { readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

// Bytes once compressed with gzip. Raise one only for something that visitors need.
const limits = {
  "dist/index.html": 2_000,
  "dist/status.css": 13_000,
  "dist/status.js": 29_000,
  "theme.js": 1_000,
};
for (const [name, limit] of Object.entries(limits)) {
  const size = gzipSync(readFileSync(new URL(name, import.meta.url)), { level: 9 }).length;
  console.log(`${name}: ${size} of ${limit} bytes`);
  if (size > limit) process.exitCode = 1;
}
