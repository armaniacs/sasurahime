// watch.js — Single owner of the live-view watcher lifecycle: the poll timer,
// the SSE AbortController, a generation token and the promise settle hook.
// Every watcher (scan, preview batch, clean job, explore, clean-progress
// interval, activity age ticker) owns exactly one instance created by this
// factory; no module keeps its own timer / controller / token / settle
// variable any more.
//
// Behaviour contract (kept identical to the pre-refactor hand-written
// lifecycles):
// - stop() invalidates every in-flight callback via the generation token,
//   clears the poll timer, aborts the SSE controller and fires the settle
//   hook exactly once (a re-entrant stop from the settle hook is a no-op).
// - schedulePoll() never stacks a second timer and never fires a callback
//   that was scheduled before a stop().
// - Fallback-to-poll paths call abortEvents() BEFORE polling so SSE and
//   polling never subscribe in parallel.
export function createWatch(options = {}) {
  const {
    pollDelayMs = 1000,
    repeat = false, // setInterval instead of a one-shot setTimeout
    canPoll = null, // extra guard consulted before scheduling a poll
  } = options;
  let pollTimer = null;
  let eventCtrl = null;
  let token = 0;
  let settle = null;

  function stop() {
    token += 1;
    if (pollTimer) {
      if (repeat) {
        window.clearInterval(pollTimer);
      } else {
        window.clearTimeout(pollTimer);
      }
      pollTimer = null;
    }
    if (eventCtrl) {
      try {
        eventCtrl.abort();
      } catch (_e) {
        // Ignore abort failures.
      }
      eventCtrl = null;
    }
    if (settle) {
      const fire = settle;
      settle = null;
      fire();
    }
  }

  function currentToken() {
    return token;
  }

  function schedulePoll(fn) {
    if (pollTimer || (canPoll && !canPoll())) {
      return;
    }
    const myToken = token;
    if (repeat) {
      pollTimer = window.setInterval(() => {
        if (myToken !== token) {
          return;
        }
        void fn();
      }, pollDelayMs);
    } else {
      pollTimer = window.setTimeout(() => {
        pollTimer = null;
        if (myToken !== token) {
          return;
        }
        void fn();
      }, pollDelayMs);
    }
  }

  function attach(controller) {
    eventCtrl = controller;
  }

  function abortEvents() {
    if (eventCtrl) {
      try {
        eventCtrl.abort();
      } catch (_e) {
        // Ignore abort failures.
      }
      eventCtrl = null;
    }
  }

  function setSettle(fn) {
    settle = fn;
  }

  function clearSettle() {
    settle = null;
  }

  return {
    stop,
    currentToken,
    schedulePoll,
    attach,
    abortEvents,
    setSettle,
    clearSettle,
  };
}
