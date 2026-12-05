// Images (`opencpu image`) read in pieces: the worker fetches the header
// and index first, then only the chunks the guest asks for, with HTTP
// range requests. Pieces are kept in the browser's Cache Storage under
// the image's id, so the next visit reads them locally.

import { GuestImage } from '../../opencpu/opencpu_wasm.js'

/** Enough for the header and the index of most images in one request. */
const FIRST_REQUEST = 64 * 1024
/** Neighbouring pieces are fetched together, up to this many bytes. */
const MAX_REQUEST = 4 * 1024 * 1024
const CACHE = 'opencpu-images'

async function fetchRange(url: string, from: number, to: number) {
  const response = await fetch(url, {
    headers: { Range: `bytes=${from}-${to - 1}` },
  })
  if (!response.ok) throw new Error(`${url}: ${response.status}`)
  const bytes = new Uint8Array(await response.arrayBuffer())
  // A server that ignores Range sends the whole image.
  return { bytes, whole: response.status === 200 }
}

export class RemoteImage {
  /** Bytes that came over the network (not from the cache). */
  fetched = 0
  /** The whole image, when the server sent it all at once. */
  private whole: Uint8Array | null = null
  private cache: Cache | null = null

  private constructor(
    readonly url: string,
    readonly image: GuestImage,
  ) {}

  static async open(url: string): Promise<RemoteImage> {
    let { bytes, whole } = await fetchRange(url, 0, FIRST_REQUEST)
    const end = GuestImage.indexEnd(bytes)
    if (!whole && bytes.length < end) {
      ;({ bytes, whole } = await fetchRange(url, 0, end))
    }
    const remote = new RemoteImage(url, new GuestImage(bytes))
    remote.fetched = bytes.length
    if (whole) remote.whole = bytes
    remote.cache = await caches.open(CACHE).catch(() => null)
    return remote
  }

  /** Where a piece is kept in Cache Storage: under the image's id, so a
   * rebuilt image never reads another's pieces. */
  private key(offset: number, length: number) {
    return new URL(
      `/__opencpu/image/${this.image.id}/${offset}-${length}`,
      location.origin,
    ).href
  }

  /** Fetches every piece the guest waits for and hands them over; false
   * if it waited for none. */
  async provideWanted(): Promise<boolean> {
    const list = this.image.wanted()
    if (list.length === 0) return false
    const pieces: Array<[number, number]> = []
    for (let i = 0; i < list.length; i += 2) pieces.push([list[i], list[i + 1]])

    // From the cache, or the whole image if the server sent it.
    const missing: Array<[number, number]> = []
    await Promise.all(
      pieces.map(async ([offset, length]) => {
        if (this.whole) {
          this.image.provide(offset, this.whole.slice(offset, offset + length))
          return
        }
        const cached = await this.cache?.match(this.key(offset, length))
        if (cached) {
          this.image.provide(offset, new Uint8Array(await cached.arrayBuffer()))
        } else {
          missing.push([offset, length])
        }
      }),
    )

    // Neighbours in one request each.
    missing.sort((a, b) => a[0] - b[0])
    const requests: Array<Array<[number, number]>> = []
    for (const piece of missing) {
      const last = requests.at(-1)
      const end = last ? last.at(-1)![0] + last.at(-1)![1] : -1
      if (
        last &&
        end === piece[0] &&
        end + piece[1] - last[0][0] <= MAX_REQUEST
      ) {
        last.push(piece)
      } else {
        requests.push([piece])
      }
    }
    await Promise.all(
      requests.map(async (group) => {
        const from = group[0][0]
        const to = group.at(-1)![0] + group.at(-1)![1]
        const { bytes, whole } = await fetchRange(this.url, from, to)
        this.fetched += bytes.length
        if (whole) this.whole = bytes
        const base = whole ? 0 : from
        for (const [offset, length] of group) {
          const piece = bytes.slice(offset - base, offset - base + length)
          this.image.provide(offset, piece)
          void this.cache?.put(this.key(offset, length), new Response(piece))
        }
      }),
    )
    return true
  }
}
