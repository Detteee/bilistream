import { initNotifySettings, loadNotifySettings, refreshNotifyStatus as refreshQqStatus } from './notify.js';
import { initNotifyNode } from './notify-node.js';
import { initNotifyLlm } from './notify-llm.js';
import { initBili, refreshBili } from './notify-bili.js';
import { initNotifyNavigation } from './notify-navigation.js';

export { loadNotifySettings } from './notify.js';
export { openNotifyLlmModelEditor } from './notify-llm.js';
export { activateLlmTab } from './notify-llm-tabs.js';
export { revealNotifyTarget, activateNotifyPage } from './notify-navigation.js';
export async function refreshNotifyStatus() {
  await Promise.allSettled([refreshQqStatus(), refreshBili()]);
}

export function initNotifyPanel() {
  initNotifyNavigation();
  initNotifySettings();
  initNotifyNode({ reload: loadNotifySettings });
  initNotifyLlm(loadNotifySettings);
  initBili();
}
