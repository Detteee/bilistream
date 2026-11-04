// One status request and one pending wakeup, shared by load, SSE and timers.
// Keep the slot until the whole refresh (including a binding readback) ends.
export function createNotifyStatusRequest({ run, isActive, onError }) {
  let pending = null;
  let trailing = null;

  function start() {
    pending = Promise.resolve().then(() => {
      if (isActive()) return run();
    }).catch(error => {
      if (isActive()) onError(error);
    }).finally(() => {
      pending = null;
      const next = trailing;
      trailing = null;
      if (next) {
        if (isActive()) start().then(next.resolve, next.reject);
        else next.resolve();
      }
    });
    return pending;
  }

  return function refresh() {
    if (!isActive()) return Promise.resolve();
    if (pending) {
      if (!trailing) {
        trailing = {};
        trailing.promise = new Promise((resolve, reject) => Object.assign(trailing, { resolve, reject }));
      }
      return trailing.promise;
    }
    return start();
  };
}
