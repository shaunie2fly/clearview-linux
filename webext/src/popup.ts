import { isDomainDisabled, type ExtensionSettings, type OpticalState } from "./optics";

let activeHostname = "";

async function getActiveHostname(): Promise<string> {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  if (!tab?.url) return "";
  try {
    const u = new URL(tab.url);
    return u.protocol === "http:" || u.protocol === "https:" ? u.hostname : "";
  } catch {
    return "";
  }
}

function render(data: { opticalState: OpticalState; settings: ExtensionSettings; daemonConnected: boolean }): void {
  const badge = document.getElementById("daemon-badge")!;
  badge.textContent = data.daemonConnected ? "daemon live" : "daemon offline";
  badge.className = data.daemonConnected ? "badge online" : "badge";

  const globalBtn = document.getElementById("toggle-global") as HTMLButtonElement;
  globalBtn.textContent = data.settings.globalEnabled ? "ON" : "OFF";
  globalBtn.className = data.settings.globalEnabled ? "active" : "";

  const hostLabel = document.getElementById("host-label")!;
  const siteBtn = document.getElementById("toggle-site") as HTMLButtonElement;
  if (!activeHostname) {
    hostLabel.textContent = "No webpage";
    siteBtn.disabled = true;
    siteBtn.textContent = "N/A";
  } else {
    const disabled = isDomainDisabled(activeHostname, data.settings.disabledDomains);
    hostLabel.textContent = activeHostname;
    siteBtn.disabled = false;
    siteBtn.textContent = disabled ? "Re-enable" : "Disable";
    siteBtn.className = disabled ? "" : "active";
  }

  const forceDarkBtn = document.getElementById("toggle-force-dark") as HTMLButtonElement;
  forceDarkBtn.textContent = data.settings.forceDarkOverride ? "ON" : "OFF";
  forceDarkBtn.className = data.settings.forceDarkOverride ? "active" : "";

  const svgBtn = document.getElementById("toggle-svg") as HTMLButtonElement;
  svgBtn.textContent = data.settings.svgFilterEnabled ? "ON" : "OFF";
  svgBtn.className = data.settings.svgFilterEnabled ? "active" : "";

  const st = data.opticalState;
  const meta = document.getElementById("telemetry-meta")!;
  meta.textContent =
    `Palette: ${st.bg_hex} / ${st.fg_hex} • ` +
    `Tracking: ${st.letter_spacing_em.toFixed(3)}em • ` +
    `Axis: ${st.axis_deg.toFixed(0)}° • ` +
    `Backlight: ${st.target_backlight_pct}%`;
}

async function refresh(): Promise<void> {
  const status = await chrome.runtime.sendMessage({ type: "get_status" });
  if (status?.opticalState && status?.settings) {
    render(status);
  }
}

async function init(): Promise<void> {
  activeHostname = await getActiveHostname();
  await refresh();

  document.getElementById("toggle-global")!.addEventListener("click", async () => {
    const status = await chrome.runtime.sendMessage({ type: "get_status" });
    await chrome.runtime.sendMessage({
      type: "set_global_enabled",
      enabled: !status?.settings?.globalEnabled,
    });
    await refresh();
  });

  document.getElementById("toggle-site")!.addEventListener("click", async () => {
    if (!activeHostname) return;
    await chrome.runtime.sendMessage({
      type: "toggle_domain",
      hostname: activeHostname,
    });
    await refresh();
  });

  document.getElementById("toggle-force-dark")!.addEventListener("click", async () => {
    const status = await chrome.runtime.sendMessage({ type: "get_status" });
    await chrome.runtime.sendMessage({
      type: "set_force_dark",
      enabled: !status?.settings?.forceDarkOverride,
    });
    await refresh();
  });

  document.getElementById("toggle-svg")!.addEventListener("click", async () => {
    const status = await chrome.runtime.sendMessage({ type: "get_status" });
    await chrome.runtime.sendMessage({
      type: "set_svg_filter",
      enabled: !status?.settings?.svgFilterEnabled,
    });
    await refresh();
  });
}

void init();
