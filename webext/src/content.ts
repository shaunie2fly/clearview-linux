import {
  DEFAULT_OPTICAL_STATE,
  DEFAULT_SETTINGS,
  buildDirectionalKernel,
  buildOpticalCss,
  isBrightPage,
  isDomainDisabled,
  type ExtensionSettings,
  type OpticalState,
} from "./optics";

const STYLE_ID = "clearview-style";
const SVG_ID = "clearview-svg-filter";

let pageWasBright: boolean | null = null;
let rafPending = false;

function detectOriginalBrightness(): boolean {
  if (pageWasBright !== null) return pageWasBright;
  const body = document.body;
  const html = document.documentElement;
  if (!body || !html) return false;
  pageWasBright = isBrightPage(getComputedStyle(body).backgroundColor, getComputedStyle(html).backgroundColor);
  return pageWasBright;
}

function removeInjected(): void {
  document.getElementById(STYLE_ID)?.remove();
  document.getElementById(SVG_ID)?.remove();
}

function ensureSvgFilter(state: OpticalState): void {
  const existing = document.getElementById(SVG_ID);
  const kernel = buildDirectionalKernel(state.axis_deg, state.sharpen_strength);
  if (existing) {
    const matrix = existing.querySelector("feConvolveMatrix");
    if (matrix) matrix.setAttribute("kernelMatrix", kernel);
    return;
  }
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.id = SVG_ID;
  svg.setAttribute("width", "0");
  svg.setAttribute("height", "0");
  svg.style.position = "absolute";
  svg.style.pointerEvents = "none";

  const defs = document.createElementNS(ns, "defs");
  const filter = document.createElementNS(ns, "filter");
  filter.id = "clearview-dir-filter";
  filter.setAttribute("color-interpolation-filters", "sRGB");

  const conv = document.createElementNS(ns, "feConvolveMatrix");
  conv.setAttribute("order", "3");
  conv.setAttribute("preserveAlpha", "true");
  conv.setAttribute("kernelMatrix", kernel);

  filter.appendChild(conv);
  defs.appendChild(filter);
  svg.appendChild(defs);
  document.documentElement.appendChild(svg);
}

async function applyCurrentState(): Promise<void> {
  const data = await chrome.storage.local.get(["opticalState", "settings"]);
  const state: OpticalState = (data.opticalState as OpticalState | undefined) ?? DEFAULT_OPTICAL_STATE;
  const settings: ExtensionSettings = {
    ...DEFAULT_SETTINGS,
    ...(data.settings as Partial<ExtensionSettings> | undefined),
  };

  const disabledHere = isDomainDisabled(location.hostname, settings.disabledDomains);
  if (!settings.globalEnabled || !state.enabled || disabledHere) {
    removeInjected();
    return;
  }

  const bright = detectOriginalBrightness();
  const applyDark = (bright || settings.forceDarkOverride) && state.smart_dark_amount > 0.01;
  const applySvgFilter = settings.svgFilterEnabled && state.sharpen_strength > 0.01;

  const css = buildOpticalCss(state, { applyDark, applySvgFilter });
  if (!css) {
    removeInjected();
    return;
  }

  if (applySvgFilter) {
    ensureSvgFilter(state);
  } else {
    document.getElementById(SVG_ID)?.remove();
  }

  let style = document.getElementById(STYLE_ID) as HTMLStyleElement | null;
  if (!style) {
    style = document.createElement("style");
    style.id = STYLE_ID;
    document.documentElement.appendChild(style);
  }
  if (style.textContent !== css) {
    style.textContent = css;
  }
}

function scheduleApply(): void {
  if (rafPending) return;
  rafPending = true;
  requestAnimationFrame(() => {
    rafPending = false;
    void applyCurrentState();
  });
}

chrome.runtime.onMessage.addListener((message) => {
  if (message?.type === "clearview_refresh") {
    scheduleApply();
  }
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && (changes.opticalState || changes.settings)) {
    scheduleApply();
  }
});

scheduleApply();
