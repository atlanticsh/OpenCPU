// OpenCPU's Service Worker: lets the browser reach servers running in the
// guest. A request for `<scope>port/8000/some/path` becomes an HTTP request
// to the guest server listening on port 8000, for `/some/path`; the page
// that runs the guest carries it there and back. Requests made by such a
// page for absolute paths (`/style.css`) go to the same port.
//
// The page tells this worker which ports it serves (`opencpu-ports`); since
// the browser may stop this worker and forget that, a request for an
// unknown port asks the open pages.

/** Port → the page (window client) that serves it. */
const owners = new Map()

self.addEventListener('install', () => self.skipWaiting())
self.addEventListener('activate', (event) =>
  event.waitUntil(self.clients.claim()),
)

self.addEventListener('message', (event) => {
  if (event.data?.type !== 'opencpu-ports' || !event.source) return
  for (const [port, client] of owners) {
    if (client.id === event.source.id) owners.delete(port)
  }
  for (const port of event.data.ports) owners.set(port, event.source)
})

const scope = () => new URL(self.registration.scope).pathname
const portPrefix = () => `${scope()}port/`

/** The guest port and path a request is for, or null. */
function target(request) {
  const url = new URL(request.url)
  if (url.origin !== self.location.origin) return null
  const prefix = portPrefix()
  if (url.pathname.startsWith(prefix)) {
    const match = url.pathname.slice(prefix.length).match(/^(\d+)(\/.*)?$/)
    if (!match) return null
    return { port: Number(match[1]), path: (match[2] ?? '/') + url.search }
  }
  // A page served from a port asked for an absolute path.
  if (request.referrer) {
    const from = new URL(request.referrer)
    if (
      from.origin === self.location.origin &&
      from.pathname.startsWith(prefix)
    ) {
      const match = from.pathname.slice(prefix.length).match(/^(\d+)(\/|$)/)
      if (match)
        return { port: Number(match[1]), path: url.pathname + url.search }
    }
  }
  return null
}

/** Asks every open page which ports it serves. */
async function findOwner(port) {
  const known = owners.get(port)
  if (known && (await self.clients.get(known.id))) return known
  const pages = await self.clients.matchAll({
    type: 'window',
    includeUncontrolled: true,
  })
  const answers = pages.map(
    (page) =>
      new Promise((resolve) => {
        const channel = new MessageChannel()
        channel.port1.onmessage = (event) =>
          resolve(event.data.includes(port) ? page : null)
        page.postMessage({ type: 'opencpu-ports?' }, [channel.port2])
        setTimeout(() => resolve(null), 1000)
      }),
  )
  const owner = (await Promise.all(answers)).find(Boolean)
  if (owner) owners.set(port, owner)
  return owner ?? null
}

function plain(status, text) {
  return new Response(`${text}\n`, {
    status,
    headers: { 'content-type': 'text/plain; charset=utf-8' },
  })
}

async function forward(port, path, request) {
  const owner = await findOwner(port)
  if (!owner)
    return plain(502, `No running guest has a server on port ${port}.`)
  const body = ['GET', 'HEAD'].includes(request.method)
    ? null
    : await request.arrayBuffer()
  const channel = new MessageChannel()
  const reply = new Promise((resolve) => {
    channel.port1.onmessage = (event) => resolve(event.data)
  })
  owner.postMessage(
    {
      type: 'opencpu-http',
      port,
      request: {
        method: request.method,
        path,
        headers: [...request.headers],
        body,
      },
    },
    body ? [channel.port2, body] : [channel.port2],
  )
  const answer = await reply
  if (answer.error) return plain(answer.status, answer.error)
  const { status, statusText, headers, body: bytes } = answer.response
  if (status < 200)
    return plain(502, `The server on port ${port} answered ${status}.`)
  return new Response([204, 205, 304].includes(status) ? null : bytes, {
    status,
    statusText,
    headers,
  })
}

self.addEventListener('fetch', (event) => {
  const to = target(event.request)
  if (to) event.respondWith(forward(to.port, to.path, event.request))
})
