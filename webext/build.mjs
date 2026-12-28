import { build } from "esbuild";
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

const root = path.dirname(new URL(import.meta.url).pathname);
const distDir = path.join(root, "dist");
rmSync(distDir, { recursive: true, force: true });

const targets = ["chrome", "firefox"];
for (const target of targets) {
  mkdirSync(path.join(distDir, target), { recursive: true });
}

const shared = {
  bundle: true,
  minify: false,
  sourcemap: false,
  target: ["es2022"],
  logLevel: "info",
};

await Promise.all([
  // Testable optics ESM module
  build({
    ...shared,
    entryPoints: [path.join(root, "src/optics.ts")],
    format: "esm",
    outfile: path.join(distDir, "optics.mjs"),
  }),
  // Chrome MV3 (service_worker as ES module)
  build({
    ...shared,
    entryPoints: [path.join(root, "src/background.ts")],
    format: "esm",
    outfile: path.join(distDir, "chrome/background.js"),
  }),
  build({
    ...shared,
    entryPoints: [path.join(root, "src/content.ts")],
    format: "iife",
    outfile: path.join(distDir, "chrome/content.js"),
  }),
  build({
    ...shared,
    entryPoints: [path.join(root, "src/popup.ts")],
    format: "iife",
    outfile: path.join(distDir, "chrome/popup.js"),
  }),
  // Firefox MV3 (event page scripts as IIFE)
  build({
    ...shared,
    entryPoints: [path.join(root, "src/background.ts")],
    format: "iife",
    outfile: path.join(distDir, "firefox/background.js"),
  }),
  build({
    ...shared,
    entryPoints: [path.join(root, "src/content.ts")],
    format: "iife",
    outfile: path.join(distDir, "firefox/content.js"),
  }),
  build({
    ...shared,
    entryPoints: [path.join(root, "src/popup.ts")],
    format: "iife",
    outfile: path.join(distDir, "firefox/popup.js"),
  }),
]);

const baseManifest = JSON.parse(readFileSync(path.join(root, "manifest.json"), "utf8"));

for (const target of targets) {
  cpSync(path.join(root, "src/popup.html"), path.join(distDir, target, "popup.html"));
}

writeFileSync(
  path.join(distDir, "chrome/manifest.json"),
  `${JSON.stringify(baseManifest, null, 2)}\n`,
);

const firefoxManifest = {
  ...baseManifest,
  background: {
    scripts: ["background.js"],
  },
  browser_specific_settings: {
    gecko: {
      id: "clearview-linux@local.invalid",
      strict_min_version: "121.0",
    },
  },
};
writeFileSync(
  path.join(distDir, "firefox/manifest.json"),
  `${JSON.stringify(firefoxManifest, null, 2)}\n`,
);
