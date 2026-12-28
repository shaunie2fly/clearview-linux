export interface OpticalState {
  type: "optical_state";
  enabled: boolean;
  axis_deg: number;
  sharpen_strength: number;
  halo_clamp: number;
  smart_dark_amount: number;
  bg_hex: string;
  fg_hex: string;
  letter_spacing_em: number;
  target_backlight_pct: number;
}

export interface ExtensionSettings {
  globalEnabled: boolean;
  disabledDomains: string[];
  svgFilterEnabled: boolean;
  forceDarkOverride: boolean;
}

export const DEFAULT_OPTICAL_STATE: OpticalState = {
  type: "optical_state",
  enabled: true,
  axis_deg: 90.0,
  sharpen_strength: 0.35,
  halo_clamp: 0.18,
  smart_dark_amount: 1.0,
  bg_hex: "#16181D",
  fg_hex: "#D6DAE2",
  letter_spacing_em: 0.028,
  target_backlight_pct: 42,
};

export const DEFAULT_SETTINGS: ExtensionSettings = {
  globalEnabled: true,
  disabledDomains: [],
  svgFilterEnabled: false,
  forceDarkOverride: false,
};

export function parseCssColorToRgba(raw: string): [number, number, number, number] | null {
  const s = raw.trim().toLowerCase();
  if (!s || s === "transparent") return [0, 0, 0, 0];

  const hex = s.startsWith("#") ? s.slice(1) : null;
  if (hex !== null) {
    if (hex.length === 3 && /^[0-9a-f]{3}$/.test(hex)) {
      return [
        parseInt(hex[0] + hex[0], 16),
        parseInt(hex[1] + hex[1], 16),
        parseInt(hex[2] + hex[2], 16),
        1,
      ];
    }
    if (hex.length === 6 && /^[0-9a-f]{6}$/.test(hex)) {
      return [
        parseInt(hex.slice(0, 2), 16),
        parseInt(hex.slice(2, 4), 16),
        parseInt(hex.slice(4, 6), 16),
        1,
      ];
    }
    return null;
  }

  const m = s.match(/^rgba?\(\s*([0-9.]+)\s*,\s*([0-9.]+)\s*,\s*([0-9.]+)(?:\s*,\s*([0-9.]+))?\s*\)$/);
  if (!m) return null;
  const r = Math.min(255, Math.max(0, Number(m[1])));
  const g = Math.min(255, Math.max(0, Number(m[2])));
  const b = Math.min(255, Math.max(0, Number(m[3])));
  const a = m[4] === undefined ? 1 : Math.min(1, Math.max(0, Number(m[4])));
  return [r, g, b, a];
}

export function relativeLuma(r: number, g: number, b: number): number {
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
}

export function isBrightPage(bodyBg: string, htmlBg: string): boolean {
  const body = parseCssColorToRgba(bodyBg);
  if (body && body[3] > 0.1) {
    return relativeLuma(body[0], body[1], body[2]) > 0.7;
  }
  const html = parseCssColorToRgba(htmlBg);
  if (html && html[3] > 0.1) {
    return relativeLuma(html[0], html[1], html[2]) > 0.7;
  }
  // Browser default canvas behind transparent body/html is pure white.
  return true;
}

export function isDomainDisabled(hostname: string, disabledDomains: string[]): boolean {
  const h = hostname.trim().toLowerCase();
  if (!h) return false;
  return disabledDomains.some((d) => d.trim().toLowerCase() === h);
}

/** Normalized 3x3 directional sharpening kernel for SVG <feConvolveMatrix> (sum = 1.0). */
export function buildDirectionalKernel(axisDeg: number, strength: number): string {
  const rad = (axisDeg * Math.PI) / 180;
  const dx = Math.cos(rad);
  const dy = Math.sin(rad);
  const k = Math.max(0, Math.min(1, strength)) * 0.6;

  // Weight neighbors along axis direction vs orthogonal direction.
  const wN = dy * dy * k;
  const wE = dx * dx * k;
  const wNE = Math.max(0, (dx + dy) * (dx + dy) * 0.25) * k * 0.5;
  const wNW = Math.max(0, (-dx + dy) * (-dx + dy) * 0.25) * k * 0.5;

  const sideSum = 2 * (wN + wE + wNE + wNW);
  const center = 1 + sideSum;

  const fmt = (n: number) => Number(n.toFixed(4)).toString();
  return [
    fmt(-wNW), fmt(-wN), fmt(-wNE),
    fmt(-wE),  fmt(center), fmt(-wE),
    fmt(-wNE), fmt(-wN), fmt(-wNW),
  ].join(" ");
}

/** Build layout-safe CSS (NEVER touches font-size; preserves img/video/canvas/svg). */
export function buildOpticalCss(
  state: OpticalState,
  opts: { applyDark: boolean; applySvgFilter: boolean },
): string {
  const rules: string[] = [];
  const lsRaw = state.letter_spacing_em;
  const ls = lsRaw > 0 ? Math.min(0.045, Math.max(0.015, lsRaw)) : 0;
  const ws = ls > 0 ? Number((ls * 1.8).toFixed(4)) : 0;

  if (ls > 0) {
    rules.push(
      `body, p, li, article, main, td, th, dd, dt, blockquote { letter-spacing: ${ls.toFixed(3)}em !important; word-spacing: ${ws.toFixed(3)}em !important; }`,
    );
  }

  if (opts.applyDark) {
    const bg = state.bg_hex || "#16181D";
    const fg = state.fg_hex || "#D6DAE2";
    rules.push(
      `html, body { background-color: ${bg} !important; color: ${fg} !important; color-scheme: dark !important; transition: background-color 0.25s ease, color 0.25s ease !important; }`,
      `main, article, section, aside, nav, header, footer, div, ul, ol, dl, li, p, pre, code, table, thead, tbody, tr, th, td, blockquote, form, fieldset, label, input, textarea, select { background-color: ${bg} !important; color: ${fg} !important; border-color: #2E3440 !important; transition: background-color 0.25s ease, color 0.25s ease !important; }`,
      `a { color: #8AB4F8 !important; }`,
      `a:visited { color: #B4A7FF !important; }`,
      `img, video, canvas, svg, picture, iframe, [role="img"] { background-color: transparent !important; filter: none !important; }`,
    );
  }

  // Never put filter: url(...) on html or body (breaks position: fixed containing blocks).
  if (opts.applySvgFilter && state.sharpen_strength > 0.01) {
    rules.push(
      `main p, article p, main li, article li, pre, code { filter: url(#clearview-dir-filter); }`,
    );
  }

  return rules.join("\n");
}
