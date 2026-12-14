import { initNotifySettings, loadNotifySettings, refreshNotifyStatus as refreshQqStatus } from './notify.js';
import { initNotifyNode } from './notify-node.js';
import { initNotifyLlm, refreshLearningOverview } from './notify-llm.js';
import { initBili, refreshBili } from './notify-bili.js';
import { initNotifyNavigation } from './notify-navigation.js';

export { loadNotifySettings } from './notify.js';
export { openNotifyLlmModelEditor } from './notify-llm.js';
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
  const refresh = document.getElementById('notify-overview-refresh');
  refresh?.addEventListener('click', async () => {
    refresh.disabled = true;
    refresh.setAttribute('aria-busy', 'true');
    try {
      await Promise.allSettled([refreshQqStatus(), refreshBili({ overview: true }), refreshLearningOverview()]);
    } finally {
      refresh.disabled = false;
      refresh.removeAttribute('aria-busy');
    }
  });
}
