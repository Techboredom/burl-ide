/* Burl Progressive Web App Service Worker (Phase 20)
 * - App-shell caching for fast installs & resilient reconnect UX (never caches /api/*)
 * - Web Push notification rendering & Approval Gate deep-link routing
 */

const CACHE_NAME = "burl-pwa-shell-v2";
const APP_SHELL_URLS = [
  "/",
  "/site.webmanifest",
  "/favicon.svg",
  "/icon-192.png",
  "/icon-512.png",
];

function sanitizeTargetUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl || "/", self.location.origin);
    if (parsed.origin !== self.location.origin || parsed.pathname.startsWith("/api/")) {
      return `${self.location.origin}/`;
    }
    return parsed.href;
  } catch {
    return `${self.location.origin}/`;
  }
}

function isControlPlaneClient(clientUrl) {
  try {
    const parsed = new URL(clientUrl);
    return parsed.origin === self.location.origin && !parsed.pathname.startsWith("/api/");
  } catch {
    return false;
  }
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(APP_SHELL_URLS).catch(() => {}))
      .then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k))
        )
      )
      .then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") return;

  const url = new URL(req.url);
  if (url.origin !== self.location.origin) return;

  // Never intercept API, metrics, health, or live preview proxy routes
  if (
    url.pathname.startsWith("/api/") ||
    url.pathname.startsWith("/metrics") ||
    url.pathname.startsWith("/health")
  ) {
    return;
  }

  // Immutable Vite-hashed static assets: cache-first
  if (url.pathname.startsWith("/assets/")) {
    event.respondWith(
      caches.match(req).then((cached) => {
        if (cached) return cached;
        return fetch(req).then((resp) => {
          if (resp.ok && !resp.redirected) {
            const copy = resp.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put(req, copy));
          }
          return resp;
        });
      })
    );
    return;
  }

  // Navigation / app shell: network-first with cached fallback for offline resilience.
  // Only cache exact "/" HTML responses that were not redirected.
  if (req.mode === "navigate") {
    event.respondWith(
      fetch(req)
        .then((resp) => {
          const ct = (resp.headers.get("content-type") || "").toLowerCase();
          if (url.pathname === "/" && resp.ok && !resp.redirected && ct.includes("text/html")) {
            const copy = resp.clone();
            caches.open(CACHE_NAME).then((cache) => cache.put("/", copy));
          }
          return resp;
        })
        .catch(() => caches.match("/").then((cached) => cached || Response.error()))
    );
  }
});

self.addEventListener("push", (event) => {
  let payload = {
    title: "Burl",
    body: "A job update requires your attention.",
    tag: "burl-notification",
    url: "/",
    job_id: null,
    request_id: null,
    event: "burl.notification",
    require_interaction: false,
  };

  if (event.data) {
    try {
      const parsed = event.data.json();
      if (parsed && typeof parsed === "object") {
        payload = { ...payload, ...parsed };
      }
    } catch {
      const text = event.data.text();
      if (text) payload.body = text;
    }
  }

  const actions =
    payload.event === "job.approval_requested"
      ? [{ action: "open", title: "Review & Approve" }]
      : [{ action: "open", title: "Open in Burl" }];

  event.waitUntil(
    self.registration.showNotification(payload.title || "Burl", {
      body: payload.body,
      icon: "/icon-192.png",
      badge: "/icon-192.png",
      tag: payload.tag || "burl-notification",
      renotify: true,
      requireInteraction: Boolean(payload.require_interaction),
      data: {
        url: sanitizeTargetUrl(payload.url),
        job_id: payload.job_id || null,
        request_id: payload.request_id || null,
        event: payload.event || null,
      },
      actions,
    })
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  const targetUrl = sanitizeTargetUrl(data.url);

  event.waitUntil(
    self.clients
      .matchAll({ type: "window", includeUncontrolled: true })
      .then(async (clients) => {
        for (const client of clients) {
          if (isControlPlaneClient(client.url) && "focus" in client) {
            await client.focus();
            client.postMessage({
              type: "burl:navigate",
              url: targetUrl,
              job_id: data.job_id || null,
              request_id: data.request_id || null,
              event: data.event || null,
            });
            return;
          }
        }
        if (self.clients.openWindow) {
          return self.clients.openWindow(targetUrl);
        }
      })
  );
});
