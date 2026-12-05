// The user's files, kept between visits in the origin private file system
// (OPFS): what `GuestProcess.save_files` gives, which holds what changed
// over the image. The page can forget them; the worker reads and writes.

const filesName = (key: string) => `opencpu-files-${key}.bin`

/** OPFS's synchronous access, which only workers have (missing from the
 * DOM's types). */
type SyncAccess = {
  truncate: (size: number) => void
  write: (data: Uint8Array, options: { at: number }) => number
  flush: () => void
  close: () => void
}
type WorkerFileHandle = FileSystemFileHandle & {
  createSyncAccessHandle: () => Promise<SyncAccess>
}

/** Files saved by `saveFiles` under `key`, if any. */
export async function loadFiles(key: string): Promise<Uint8Array | null> {
  try {
    const root = await navigator.storage.getDirectory()
    const handle = await root.getFileHandle(filesName(key))
    return new Uint8Array(await (await handle.getFile()).arrayBuffer())
  } catch {
    return null
  }
}

/** Keeps `bytes` (from `GuestProcess.save_files`) under `key`. */
export async function saveFiles(key: string, bytes: Uint8Array) {
  const root = await navigator.storage.getDirectory()
  const handle = await root.getFileHandle(filesName(key), { create: true })
  // Synchronous access handles: available in dedicated workers (where
  // this runs) in every browser with OPFS.
  const access = await (handle as WorkerFileHandle).createSyncAccessHandle()
  try {
    access.truncate(0)
    access.write(bytes, { at: 0 })
    access.flush()
  } finally {
    access.close()
  }
}

/** Forgets the files kept under `key` (the next start is the image's). */
export async function removeFiles(key: string) {
  const root = await navigator.storage.getDirectory()
  await root.removeEntry(filesName(key)).catch(() => {})
}
