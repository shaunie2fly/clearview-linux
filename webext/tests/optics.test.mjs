import assert from "node:assert/strict";
import test from "node:test";
import {
  DEFAULT_OPTICAL_STATE,
  buildDirectionalKernel,
  buildOpticalCss,
  isBrightPage,
  isDomainDisabled,
  parseCssColorToRgba,
  relativeLuma,
} from "../dist/optics.mjs";

test("parseCssColorToRgba and relativeLuma", () => {
  assert.deepEqual(parseCssColorToRgba("#fff"), [255, 255, 255, 1]);
  assert.deepEqual(parseCssColorToRgba("#16181D"), [22, 24, 29, 1]);
  assert.deepEqual(parseCssColorToRgba("rgba(10, 20, 30, 0.5)"), [10, 20, 30, 0.5]);
  assert.deepEqual(parseCssColorToRgba("transparent"), [0, 0, 0, 0]);
  assert.ok(Math.abs(relativeLuma(255, 255, 255) - 1) < 1e-9);
  assert.ok(relativeLuma(22, 24, 29) < 0.1);
});

test("isBrightPage detects bright vs dark backgrounds", () => {
  assert.equal(isBrightPage("rgb(255, 255, 255)", "rgba(0, 0, 0, 0)"), true);
  assert.equal(isBrightPage("rgba(0, 0, 0, 0)", "rgb(240, 242, 245)"), true);
  assert.equal(isBrightPage("rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)"), true);
  assert.equal(isBrightPage("rgb(22, 24, 29)", "rgb(255, 255, 255)"), false);
  assert.equal(isBrightPage("rgba(0, 0, 0, 0)", "#12151B"), false);
});

test("buildOpticalCss never modifies font-size and preserves media", () => {
  const css = buildOpticalCss(DEFAULT_OPTICAL_STATE, {
    applyDark: true,
    applySvgFilter: true,
  });
  assert.ok(!css.includes("font-size"), "CSS must never alter font-size");
  assert.ok(css.includes("#16181D"));
  assert.ok(css.includes("#D6DAE2"));
  assert.ok(css.includes("letter-spacing: 0.028em"));
  assert.ok(css.includes("word-spacing: 0.050em"));
  assert.ok(css.includes("img, video, canvas, svg"));
  assert.ok(css.includes("main p, article p"));
  assert.ok(!/html[^{]*\{[^}]*filter:\s*url/i.test(css));
  assert.ok(!/body[^{]*\{[^}]*filter:\s*url/i.test(css));
});

test("buildDirectionalKernel sums to 1.0 across angles", () => {
  for (const deg of [0, 45, 90, 135]) {
    const nums = buildDirectionalKernel(deg, 0.5).split(" ").map(Number);
    assert.equal(nums.length, 9);
    const sum = nums.reduce((a, b) => a + b, 0);
    assert.ok(Math.abs(sum - 1.0) < 0.005, `deg=${deg} sum=${sum}`);
  }
});

test("isDomainDisabled matches case-insensitively", () => {
  assert.equal(isDomainDisabled("docs.rs", ["DOCS.RS", "github.com"]), true);
  assert.equal(isDomainDisabled("example.com", ["docs.rs"]), false);
});
