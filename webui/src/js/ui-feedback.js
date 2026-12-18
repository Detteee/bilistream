// Small, dependency-free motion and state helpers shared by the admin console.
// State lives on the element through data attributes so the helper remains
// compatible with the app's strict CSP and with server-rendered controls.

const feedbackTimers = new WeakMap();
const busyStates = new WeakMap();
const numberFrames = new WeakMap();

function ownerDocument(element, supplied) {
  return supplied || element?.ownerDocument || globalThis.document;
}

function viewFor(document) {
  return document?.defaultView || globalThis;
}

export function prefersReducedMotion(document = globalThis.document) {
  return Boolean(document?.defaultView?.matchMedia?.('(prefers-reduced-motion: reduce)')?.matches);
}

function clearFeedbackTimer(control) {
  const timer = feedbackTimers.get(control);
  if (timer != null) {
    clearTimeout(timer);
    feedbackTimers.delete(control);
  }
}

function iconUse(control) {
  // The app's sprite uses href. Keep the fallback selector simple because
  // Firefox rejects an escaped namespace attribute in a comma selector.
  return control?.querySelector?.('svg use[href]')
    || control?.querySelector?.('svg use')
    || null;
}

function hasOriginalIcon(control) {
  return Boolean(control?.dataset
    && Object.prototype.hasOwnProperty.call(control.dataset, 'feedbackOriginalIcon'));
}

export function resetFeedback(control) {
  if (!control) return;
  clearFeedbackTimer(control);
  const icon = iconUse(control);
  const originalIcon = control.dataset?.feedbackOriginalIcon;
  if (icon && originalIcon != null) icon.setAttribute('href', originalIcon);
  control.querySelector?.(':scope > .ui-feedback-check')?.remove();
  if (control.dataset) {
    delete control.dataset.feedback;
    delete control.dataset.feedbackOriginalIcon;
  }
}

export function markDone(control, { duration = 1400 } = {}) {
  if (!control) return;
  clearFeedbackTimer(control);
  const icon = iconUse(control);
  if (icon && !hasOriginalIcon(control)) {
    control.dataset.feedbackOriginalIcon = icon.getAttribute('href') || '';
    icon.setAttribute('href', '#i-check');
  } else if (icon) {
    icon.setAttribute('href', '#i-check');
  } else if (!control.querySelector?.(':scope > .ui-feedback-check')) {
    const document = ownerDocument(control);
    if (!document?.createElementNS) {
      control.dataset.feedback = 'done';
      feedbackTimers.set(control, setTimeout(() => resetFeedback(control), duration));
      return;
    }
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.classList.add('ui-feedback-check');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
    path.setAttribute('d', 'm5 12 4 4L19 6');
    svg.append(path);
    control.append(svg);
  }
  control.dataset.feedback = 'done';
  feedbackTimers.set(control, setTimeout(() => resetFeedback(control), duration));
}

export function setBusy(control, busy) {
  if (!control) return;
  if (busy) {
    // A new operation supersedes a previous success cue on the same control.
    // Clearing it here keeps the icon and timer from describing stale work.
    resetFeedback(control);
    if (!busyStates.has(control)) {
      const document = ownerDocument(control);
      busyStates.set(control, {
        disabled: Boolean(control.disabled),
        ariaBusy: control.getAttribute?.('aria-busy'),
        document,
        focused: document?.activeElement === control,
      });
    }
    control.disabled = true;
    control.dataset.busy = 'true';
    control.setAttribute('aria-busy', 'true');
    return;
  }
  const previous = busyStates.get(control);
  if (previous) {
    control.disabled = previous.disabled;
    if (previous.ariaBusy == null) control.removeAttribute?.('aria-busy');
    else control.setAttribute('aria-busy', previous.ariaBusy);
    busyStates.delete(control);
    // Disabling a focused button moves focus to the document body in some
    // browsers. Restore it only when it is still effectively lost; if the
    // user moved to another control while work ran, leave their focus there.
    if (previous.focused && !control.disabled && control.isConnected !== false
      && previous.document?.activeElement === previous.document.body) {
      control.focus?.({ preventScroll: true });
    }
  } else {
    control.disabled = false;
    control.removeAttribute?.('aria-busy');
  }
  delete control.dataset.busy;
}

export async function withBusy(control, task, { done = true, duration = 1400 } = {}) {
  setBusy(control, true);
  try {
    const result = await task();
    setBusy(control, false);
    if (done) markDone(control, { duration });
    return result;
  } catch (error) {
    setBusy(control, false);
    resetFeedback(control);
    throw error;
  }
}

function defaultRequestFrame(view, callback) {
  if (typeof view.requestAnimationFrame === 'function') return view.requestAnimationFrame(callback);
  return setTimeout(() => callback(typeof view.performance?.now === 'function' ? view.performance.now() : Date.now()), 16);
}

function defaultCancelFrame(view, frame) {
  if (typeof view.cancelAnimationFrame === 'function') view.cancelAnimationFrame(frame);
  else clearTimeout(frame);
}

function readNumber(element) {
  const stored = Number(element?.dataset?.feedbackNumber);
  if (Number.isFinite(stored)) return stored;
  const parsed = Number.parseFloat(String(element?.textContent || '').replace(/[^0-9+-.]/g, ''));
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * Animate a numeric label without rebuilding its element. The animation is
 * cancelled per element when a newer server value arrives.
 */
export function smoothNumber(element, value, {
  duration = 220,
  formatter = number => String(Math.round(number)),
  document: suppliedDocument,
  requestAnimationFrame = null,
  cancelAnimationFrame = null,
  now = null,
} = {}) {
  if (!element) return;
  const document = ownerDocument(element, suppliedDocument);
  const view = viewFor(document);
  const raf = requestAnimationFrame || ((callback) => defaultRequestFrame(view, callback));
  const caf = cancelAnimationFrame || ((frame) => defaultCancelFrame(view, frame));
  const previousFrame = numberFrames.get(element);
  if (previousFrame != null) {
    caf(previousFrame);
    numberFrames.delete(element);
  }

  const target = Number(value);
  const current = readNumber(element);
  if (Number.isFinite(target) && target === current) {
    element.textContent = formatter(target);
    element.dataset.feedbackNumber = String(target);
    return;
  }
  if (!Number.isFinite(target)) {
    element.textContent = '';
    delete element.dataset.feedbackNumber;
    return;
  }
  if (prefersReducedMotion(document) || document?.hidden) {
    element.textContent = formatter(target);
    element.dataset.feedbackNumber = String(target);
    return;
  }

  const startValue = readNumber(element);
  const clock = now || (() => (typeof view.performance?.now === 'function' ? view.performance.now() : Date.now()));
  const started = clock();
  const tick = timestamp => {
    if (element.isConnected === false) {
      numberFrames.delete(element);
      return;
    }
    if (prefersReducedMotion(document) || document?.hidden) {
      element.textContent = formatter(target);
      element.dataset.feedbackNumber = String(target);
      numberFrames.delete(element);
      return;
    }
    const progress = Math.min(1, Math.max(0, (timestamp - started) / duration));
    const current = startValue + (target - startValue) * (1 - Math.pow(1 - progress, 3));
    element.textContent = formatter(current);
    element.dataset.feedbackNumber = String(current);
    if (progress >= 1) {
      element.textContent = formatter(target);
      element.dataset.feedbackNumber = String(target);
      numberFrames.delete(element);
      return;
    }
    numberFrames.set(element, raf(tick));
  };
  numberFrames.set(element, raf(tick));
}

export function cancelNumberAnimation(element, { document: suppliedDocument, cancelAnimationFrame = null } = {}) {
  const frame = numberFrames.get(element);
  if (frame == null) return;
  const document = ownerDocument(element, suppliedDocument);
  const view = viewFor(document);
  (cancelAnimationFrame || ((id) => defaultCancelFrame(view, id)))(frame);
  numberFrames.delete(element);
}
