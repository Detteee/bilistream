// account-menu.js — behaviour for the appbar account slot. The avatar-only
// chip and its hover panel are painted by status-cards.js (which owns the
// status payload); this module owns what only the admin bundle can reach: the
// password-gate login/logout slot, the settings jump, and Escape dismissal.
//
// The panel itself opens through `:hover` / `:focus-within` in styles.css, so
// there is no click-outside state machine here. Escape only has to cancel a
// showing that the pointer is still hovering; `.is-dismissed` is cleared the
// next time the pointer enters the chip or focus returns from outside.

import { getWebUiAuth, promptWebUiLogin, refreshWebUiAuth } from './api.js';
import { showNotification } from './dom.js';

/// Shows 登录 while the password gate is up and the header avatar otherwise.
/// The CSS sibling rule `#account-login:not(.hidden) ~ .account-menu` hides the
/// chip slot, so a late status repaint can never bring the avatar back while
/// the gate is closed.
function renderAccountAuth(auth) {
  const gated = Boolean(auth?.required) && !auth?.authenticated;
  document.getElementById('account-login')?.classList.toggle('hidden', !gated);
  // 退出账号 exists only when a panel password is actually set: without one
  // there is no session to end (the header logout icon behaves the same way).
  // The row hides with its button, so the panel never keeps an empty gap and
  // the CSS needs no `:has()` on a child class.
  const canLogout = Boolean(auth?.required) && !gated;
  document.getElementById('account-panel-logout')?.classList.toggle('hidden', !canLogout);
  document.getElementById('account-panel-actions')?.classList.toggle('hidden', !canLogout);
}

export function initAccountMenu({ openSettings } = {}) {
  const menu = document.getElementById('account-menu');
  const chip = document.getElementById('account-badge');
  const panelSettings = document.getElementById('account-panel-settings');
  const panelLogout = document.getElementById('account-panel-logout');
  const login = document.getElementById('account-login');
  const dismiss = () => menu?.classList.add('is-dismissed');
  // A click focuses the chip, so `:focus-within` would otherwise keep the
  // panel open over the settings view it just navigated to.
  const openAndDismiss = () => {
    dismiss();
    openSettings?.();
  };

  chip?.addEventListener('click', openAndDismiss);
  panelSettings?.addEventListener('click', openAndDismiss);
  // Delegate to the header icon: one POST /api/logout handler, one reload.
  panelLogout?.addEventListener('click', () => document.getElementById('webui-logout')?.click());
  login?.addEventListener('click', () => {
    promptWebUiLogin()
      .then(() => refreshWebUiAuth())
      .catch(error => showNotification(error?.message || '无法打开登录面板', 'error'));
  });

  // Escape cancels the hover panel; re-hovering the chip (or tabbing back in
  // from outside) rearms it.
  document.addEventListener('keydown', event => {
    if (event.key !== 'Escape' || !menu) return;
    if (!menu.matches(':hover') && !menu.matches(':focus-within')) return;
    dismiss();
    if (menu.contains(document.activeElement)) chip?.focus({ preventScroll: true });
  });
  chip?.addEventListener('pointerenter', () => menu?.classList.remove('is-dismissed'));
  menu?.addEventListener('focusout', event => {
    if (!menu.contains(event.relatedTarget)) menu.classList.remove('is-dismissed');
  });

  document.addEventListener('webui-auth-changed', event => renderAccountAuth(event.detail));
  // boot() wires this before ensureWebUiAccess() resolves, so the initial call
  // usually sees null; the event above carries the real answer.
  renderAccountAuth(getWebUiAuth());
}