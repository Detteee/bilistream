import { initNotifySettings, loadNotifySettings, refreshNotifyStatus as refreshQqStatus } from './notify.js';
import { initNotifyNode } from './notify-node.js';
import { initNotifyLlm } from './notify-llm.js';
import { initBili, refreshBili } from './notify-bili.js';

export { loadNotifySettings } from './notify.js';
export async function refreshNotifyStatus() {
  await Promise.allSettled([refreshQqStatus(), refreshBili()]);
}

export function initNotifyPanel() {
  initNotifySettings();
  initNotifyNode({ reload: loadNotifySettings });
  initNotifyLlm(loadNotifySettings);
  initBili();
}
