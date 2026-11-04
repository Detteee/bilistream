import { initNotifySettings, loadNotifySettings } from './notify.js';
import { initNotifyNode } from './notify-node.js';
import { initNotifyLlm } from './notify-llm.js';

export { loadNotifySettings, refreshNotifyStatus } from './notify.js';

export function initNotifyPanel() {
  initNotifySettings();
  initNotifyNode({ reload: loadNotifySettings });
  initNotifyLlm(loadNotifySettings);
}
