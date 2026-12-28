import { DEFAULT_OPTICAL_STATE, DEFAULT_SETTINGS, type ExtensionSettings, type OpticalState } from "./optics";

const WS_URL = "ws://127.0.0.1:47821";
const KEEPALIVE_ALARM = "clearview-keepalive";

let socket: WebSocket | null = null;
let reconnectDelayMs = 2000;
let reconnectAlarmScheduled = false;

async function getStored(): Promise<{ opticalState: OpticalState; settings: ExtensionSettings; daemonConnected: boolean }> {
  const data = await chrome.storage.local.get(["opticalState", "settings", "daemonConnected"]);
  return {
    opticalState: (data.opticalState as OpticalState | undefined) ?? DEFAULT_OPTICAL_STATE,
    settings: { ...DEFAULT_SETTINGS, ...(data.settings as Partial<ExtensionSettings> | undefined) },
    daemonConnected: Boolean(data.daemonConnected),
  };
}

async function updateBadge(connected: boolean, enabled: boolean): Promise<void> {
  if (!enabled) {
    await chrome.action.setBadgeText({ text: "OFF" });
    await chrome.action.setBadgeBackgroundColor({ color: "#5C6370" });
  } else if (!connected) {
    await chrome.action.setBadgeText({ text: "!" });
    await chrome.action.setBadgeBackgroundColor({ color: "#C27D38" });
  } else {
    await chrome.action.setBadgeText({ text: "ON" });
    await chrome.action.setBadgeBackgroundColor({ color: "#3A8F5E" });
  }
}

async function broadcastToTabs(): Promise<void> {
  const tabs = await chrome.tabs.query({ url: ["http://*/*", "https://*/*"] });
  for (const tab of tabs) {
    if (typeof tab.id !== "number") continue;
    try {
      await chrome.tabs.sendMessage(tab.id, { type: "clearview_refresh" });
    } catch {
      // Tab has no injected content script (e.g. still loading or restricted).
    }
  }
}

function scheduleReconnect(): void {
  if (reconnectAlarmScheduled) return;
  reconnectAlarmScheduled = true;
  const delayMin = Math.max(0.1, reconnectDelayMs / 60000);
  reconnectDelayMs = Math.min(15000, reconnectDelayMs * 2);
  chrome.alarms.create("clearview-reconnect", { delayInMinutes: delayMin });
}

async function ensureConnected(): Promise<void> {
  if (socket && (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING)) {
    return;
  }
  try {
    const ws = new WebSocket(WS_URL);
    socket = ws;

    ws.addEventListener("open", async () => {
      reconnectDelayMs = 2000;
      reconnectAlarmScheduled = false;
      const { settings } = await getStored();
      await chrome.storage.local.set({ daemonConnected: true });
      await updateBadge(true, settings.globalEnabled);
    });

    ws.addEventListener("message", async (ev) => {
      if (typeof ev.data !== "string") return;
      try {
        const parsed = JSON.parse(ev.data) as Partial<OpticalState>;
        if (parsed.type === "optical_state") {
          const { settings } = await getStored();
          await chrome.storage.local.set({ opticalState: parsed });
          await updateBadge(true, settings.globalEnabled && Boolean(parsed.enabled));
          await broadcastToTabs();
        }
      } catch {
        // Ignore non-JSON or unrelated messages.
      }
    });

    const onDisconnect = async () => {
      if (socket === ws) socket = null;
      const { settings } = await getStored();
      await chrome.storage.local.set({ daemonConnected: false });
      await updateBadge(false, settings.globalEnabled);
      scheduleReconnect();
    };
    ws.addEventListener("close", onDisconnect);
    ws.addEventListener("error", onDisconnect);
  } catch {
    scheduleReconnect();
  }
}

async function ensureAlarms(): Promise<void> {
  chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.5 });
  await ensureConnected();
}

chrome.runtime.onInstalled.addListener(async () => {
  const { opticalState, settings } = await getStored();
  await chrome.storage.local.set({ opticalState, settings, daemonConnected: false });
  await updateBadge(false, settings.globalEnabled);
  await ensureAlarms();
});

chrome.runtime.onStartup.addListener(async () => {
  await ensureAlarms();
});

chrome.alarms.onAlarm.addListener(async (alarm) => {
  if (alarm.name === "clearview-reconnect") {
    reconnectAlarmScheduled = false;
  }
  if (alarm.name === KEEPALIVE_ALARM || alarm.name === "clearview-reconnect") {
    await ensureConnected();
  }
});

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  (async () => {
    try {
      const store = await getStored();
      if (message?.type === "get_status") {
        await ensureConnected();
        sendResponse(store);
        return;
      }
      if (message?.type === "set_global_enabled") {
        const enabled = Boolean(message.enabled);
        const settings: ExtensionSettings = { ...store.settings, globalEnabled: enabled };
        await chrome.storage.local.set({ settings });
        if (socket && socket.readyState === WebSocket.OPEN) {
          socket.send(JSON.stringify({ type: "set_enabled", enabled }));
        }
        await updateBadge(store.daemonConnected, enabled);
        await broadcastToTabs();
        sendResponse({ ok: true, settings });
        return;
      }
      if (message?.type === "toggle_domain" && typeof message.hostname === "string") {
        const host = message.hostname.trim().toLowerCase();
        const exists = store.settings.disabledDomains.includes(host);
        const disabledDomains = exists
          ? store.settings.disabledDomains.filter((d) => d !== host)
          : [...store.settings.disabledDomains, host];
        const settings: ExtensionSettings = { ...store.settings, disabledDomains };
        await chrome.storage.local.set({ settings });
        await broadcastToTabs();
        sendResponse({ ok: true, settings });
        return;
      }
      if (message?.type === "set_svg_filter") {
        const settings: ExtensionSettings = {
          ...store.settings,
          svgFilterEnabled: Boolean(message.enabled),
        };
        await chrome.storage.local.set({ settings });
        await broadcastToTabs();
        sendResponse({ ok: true, settings });
        return;
      }
      if (message?.type === "set_force_dark") {
        const settings: ExtensionSettings = {
          ...store.settings,
          forceDarkOverride: Boolean(message.enabled),
        };
        await chrome.storage.local.set({ settings });
        await broadcastToTabs();
        sendResponse({ ok: true, settings });
        return;
      }
      sendResponse({ ok: false });
    } catch (err) {
      sendResponse({ ok: false, error: String(err) });
    }
  })();
  return true;
});

void ensureAlarms();
