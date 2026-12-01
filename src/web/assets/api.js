// API client: token kept in module closure, header auth only.
let token = null;

// Store a session token for subsequent requests.
export function setToken(t) {
  token = t;
}

// Exchange a one-time code for a session token and store the resume cookie.
export async function exchange(code) {
  const res = await fetch("/api/auth/exchange", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      Accept: "application/json",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ code }),
  });
  const payload = await parseJson(res);
  if (!res.ok) {
    throw toError(res.status, payload);
  }
  if (!payload || typeof payload.token !== "string") {
    const err = new Error("invalid response");
    err.code = "invalid_response";
    err.status = res.status;
    throw err;
  }
  token = payload.token;
  return payload.token;
}

// Resume an existing browser session using the HttpOnly resume cookie.
export async function resume() {
  const res = await fetch("/api/auth/resume", {
    method: "POST",
    credentials: "same-origin",
    headers: {
      Accept: "application/json",
      "X-Sasurahime-Intent": "resume",
    },
  });
  const payload = await parseJson(res);
  if (!res.ok) {
    throw toError(res.status, payload);
  }
  if (!payload || typeof payload.token !== "string") {
    const err = new Error("invalid response");
    err.code = "invalid_response";
    err.status = res.status;
    throw err;
  }
  token = payload.token;
  return payload.token;
}

// Request a clean server shutdown (allowed even in frozen mode).
export async function shutdown() {
  return req("POST", "/api/server/shutdown");
}

// Session info: which browser family is currently serving this UI.
export async function fetchSession() {
  return req("GET", "/api/session");
}

// Authed JSON request. Throws an Error with code/status on non-2xx.
export async function req(method, path, body) {
  const headers = { Accept: "application/json" };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  if (token) {
    headers["X-Sasurahime-Token"] = token;
  }
  const res = await fetch(path, {
    method,
    credentials: "same-origin",
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const payload = await parseJson(res);
  if (!res.ok) {
    throw toError(res.status, payload);
  }
  return payload;
}

// Authed binary download request. Returns the raw Response.
export async function reqBlob(path) {
  const headers = {};
  if (token) {
    headers["X-Sasurahime-Token"] = token;
  }
  const res = await fetch(path, {
    method: "GET",
    credentials: "same-origin",
    headers,
  });
  if (!res.ok) {
    const payload = await parseJson(res);
    throw toError(res.status, payload);
  }
  return res;
}

// Open an SSE stream with the token header and dispatch parsed frames.
// Uses fetch streaming so the custom header can be sent.
export function subscribeStream(path, onFrame, onFailure, onEnd) {
  const ctrl = new AbortController();
  const headers = { Accept: "text/event-stream" };
  if (token) {
    headers["X-Sasurahime-Token"] = token;
  }
  fetch(path, {
    method: "GET",
    credentials: "same-origin",
    headers,
    signal: ctrl.signal,
  })
    .then(async (res) => {
      if (!res.ok || !res.body) {
        const payload = await parseJson(res);
        throw toError(res.status, payload);
      }
      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buf = "";
      const emitFrame = (frame) => {
        let kind = "";
        const dataLines = [];
        parseFrame(frame, (k, d) => {
          if (k === "event") {
            kind = d;
          } else if (k === "data") {
            dataLines.push(d);
          }
        });
        if (dataLines.length > 0) {
          onFrame(kind || "message", dataLines.join("\n"));
        }
      };
      for (;;) {
        const part = await reader.read();
        if (part.done) {
          buf += decoder.decode();
          buf = normalizeLineBreaks(buf);
          let idx = buf.indexOf("\n\n");
          while (idx >= 0) {
            const frame = buf.slice(0, idx);
            buf = buf.slice(idx + 2);
            if (frame.trim().length > 0) {
              emitFrame(frame);
            }
            idx = buf.indexOf("\n\n");
          }
          if (buf.trim().length > 0) {
            emitFrame(buf);
          }
          if (typeof onEnd === "function") {
            onEnd();
          }
          break;
        }
        buf = normalizeLineBreaks(buf + decoder.decode(part.value, { stream: true }));
        let idx = buf.indexOf("\n\n");
        while (idx >= 0) {
          const frame = buf.slice(0, idx);
          buf = buf.slice(idx + 2);
          if (frame.trim().length > 0) {
            emitFrame(frame);
          }
          idx = buf.indexOf("\n\n");
        }
      }
    })
    .catch((err) => {
      if (err && err.name === "AbortError") {
        return;
      }
      if (typeof onFailure === "function") {
        onFailure(err);
      }
    });
  return ctrl;
}

export function subscribeEvents(jobId, onFrame, onFailure, onEnd) {
  return subscribeStream(
    "/api/jobs/" + encodeURIComponent(jobId) + "/events",
    onFrame,
    onFailure,
    onEnd
  );
}

export function subscribeScanEvents(onFrame, onFailure, onEnd) {
  return subscribeStream("/api/views/scan/events", onFrame, onFailure, onEnd);
}

export function subscribeBatchEvents(batchId, onFrame, onFailure, onEnd) {
  return subscribeStream(
    "/api/batches/" + encodeURIComponent(batchId) + "/events",
    onFrame,
    onFailure,
    onEnd
  );
}

export function subscribeExploreEvents(onFrame, onFailure, onEnd) {
  return subscribeStream("/api/explore/events", onFrame, onFailure, onEnd);
}

function normalizeLineBreaks(text) {
  return text.replaceAll("\r\n", "\n");
}

function parseFrame(frame, emit) {
  const lines = frame.split("\n");
  for (const rawLine of lines) {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (line.startsWith("event:")) {
      emit("event", line.slice(6).trim());
    } else if (line.startsWith("data:")) {
      emit("data", line.slice(5).trim());
    }
  }
}

async function parseJson(res) {
  try {
    const text = await res.text();
    if (!text) {
      return null;
    }
    return JSON.parse(text);
  } catch (_e) {
    return null;
  }
}

// Shared DOM helpers: single owner for clear/format routines.
export function clearNode(node) {
  while (node.firstChild) {
    node.removeChild(node.firstChild);
  }
}

// Shared byte formatter: guards non-numeric input to 0 B.
export function formatBytes(v) {
  const n = Number(v) || 0;
  if (n >= 1073741824) {
    return (n / 1073741824).toFixed(1) + " GiB";
  }
  if (n >= 1048576) {
    return (n / 1048576).toFixed(1) + " MiB";
  }
  if (n >= 1024) {
    return (n / 1024).toFixed(1) + " KiB";
  }
  return String(n) + " B";
}

function toError(status, payload) {
  let code = "request_failed";
  let message = "request failed";
  if (payload && payload.error) {
    if (typeof payload.error.code === "string") {
      code = payload.error.code;
    }
    if (typeof payload.error.message === "string") {
      message = payload.error.message;
    }
  }
  const err = new Error(message);
  err.code = code;
  err.status = status;
  return err;
}
