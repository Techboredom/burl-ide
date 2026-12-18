import type { UploadedProjectFile } from "../types";

export interface PreparedUploadFile {
  path: string;
  bytes: Uint8Array;
  size: number;
}

const IGNORED_SEGMENTS = new Set([".git", "__MACOSX", ".DS_Store", "Thumbs.db"]);

function normalizeRelPath(raw: string): string | null {
  const cleaned = raw.replace(/\\/g, "/").replace(/^\/+/, "");
  const parts = cleaned
    .split("/")
    .map((s) => s.trim())
    .filter((s) => s.length > 0 && s !== ".");
  if (parts.length === 0) return null;
  if (parts.some((p) => p === ".." || IGNORED_SEGMENTS.has(p))) return null;
  return parts.join("/");
}

/** Strips a single shared top-level folder when uploading a folder or zip archive
 *  so files land cleanly at the project root (e.g. `my-app/src/main.rs` -> `src/main.rs`). */
export function stripCommonTopFolder(files: PreparedUploadFile[]): PreparedUploadFile[] {
  if (files.length === 0) return files;
  const firstSlash = files[0].path.indexOf("/");
  if (firstSlash <= 0) return files;
  const prefix = files[0].path.slice(0, firstSlash + 1);
  const allSharePrefix = files.every((f) => f.path.startsWith(prefix) && f.path.length > prefix.length);
  if (!allSharePrefix) return files;
  return files.map((f) => ({
    ...f,
    path: f.path.slice(prefix.length),
  }));
}

export function uint8ToBase64(bytes: Uint8Array): string {
  const CHUNK = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += CHUNK) {
    const sub = bytes.subarray(i, Math.min(i + CHUNK, bytes.length));
    binary += String.fromCharCode(...sub);
  }
  return btoa(binary);
}

/** Lightweight client-side ZIP extractor (supports Stored method 0 and Deflate method 8 via Web Streams). */
async function extractZipFile(file: File): Promise<PreparedUploadFile[]> {
  const buf = await file.arrayBuffer();
  const view = new DataView(buf);
  const bytes = new Uint8Array(buf);

  // Locate End of Central Directory (EOCD) signature 0x06054b50 from end of file
  let eocdOffset = -1;
  const minOffset = Math.max(0, bytes.length - 65557);
  for (let i = bytes.length - 22; i >= minOffset; i--) {
    if (view.getUint32(i, true) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset < 0) {
    throw new Error(`'${file.name}' is not a valid ZIP archive`);
  }

  const totalEntries = view.getUint16(eocdOffset + 10, true);
  const cdOffset = view.getUint32(eocdOffset + 16, true);
  const decoder = new TextDecoder("utf-8", { fatal: false });
  const extracted: PreparedUploadFile[] = [];

  let offset = cdOffset;
  for (let idx = 0; idx < totalEntries && offset + 46 <= bytes.length; idx++) {
    if (view.getUint32(offset, true) !== 0x02014b50) break;

    const method = view.getUint16(offset + 10, true);
    const compSize = view.getUint32(offset + 20, true);
    const nameLen = view.getUint16(offset + 28, true);
    const extraLen = view.getUint16(offset + 30, true);
    const commentLen = view.getUint16(offset + 32, true);
    const localHeaderOffset = view.getUint32(offset + 42, true);

    const rawName = decoder.decode(bytes.subarray(offset + 46, offset + 46 + nameLen));
    offset += 46 + nameLen + extraLen + commentLen;

    if (rawName.endsWith("/")) continue; // directory entry
    const relPath = normalizeRelPath(rawName);
    if (!relPath) continue;

    if (localHeaderOffset + 30 > bytes.length) continue;
    if (view.getUint32(localHeaderOffset, true) !== 0x04034b50) continue;

    const localNameLen = view.getUint16(localHeaderOffset + 26, true);
    const localExtraLen = view.getUint16(localHeaderOffset + 28, true);
    const dataStart = localHeaderOffset + 30 + localNameLen + localExtraLen;
    const compData = bytes.subarray(dataStart, dataStart + compSize);

    let outBytes: Uint8Array;
    if (method === 0) {
      outBytes = compData.slice();
    } else if (method === 8) {
      if (typeof DecompressionStream === "undefined") {
        throw new Error("Browser does not support DecompressionStream for .zip extraction");
      }
      const ds = new DecompressionStream("deflate-raw");
      const stream = new Blob([compData]).stream().pipeThrough(ds);
      const ab = await new Response(stream).arrayBuffer();
      outBytes = new Uint8Array(ab);
    } else {
      throw new Error(`Unsupported ZIP compression method (${method}) for '${relPath}'`);
    }

    extracted.push({ path: relPath, bytes: outBytes, size: outBytes.byteLength });
  }

  return stripCommonTopFolder(extracted);
}

/** Collects files from a standard `<input type="file">` (supports both multi-file and `webkitdirectory`, plus auto-extracting `.zip` files). */
export async function prepareFilesFromFileList(
  fileList: FileList | File[],
  options?: { stripTopFolder?: boolean; extractZips?: boolean }
): Promise<PreparedUploadFile[]> {
  const arr = Array.from(fileList);
  const extractZips = options?.extractZips ?? true;
  const results: PreparedUploadFile[] = [];

  for (const file of arr) {
    if (extractZips && arr.length === 1 && file.name.toLowerCase().endsWith(".zip")) {
      const zipEntries = await extractZipFile(file);
      results.push(...zipEntries);
      continue;
    }

    const rawPath =
      (file as File & { webkitRelativePath?: string }).webkitRelativePath || file.name;
    const relPath = normalizeRelPath(rawPath);
    if (!relPath) continue;
    const ab = await file.arrayBuffer();
    const u8 = new Uint8Array(ab);
    results.push({ path: relPath, bytes: u8, size: u8.byteLength });
  }

  return options?.stripTopFolder ? stripCommonTopFolder(results) : results;
}

interface WebkitEntry {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  fullPath: string;
  file?: (cb: (f: File) => void, err?: (e: unknown) => void) => void;
  createReader?: () => { readEntries: (cb: (entries: WebkitEntry[]) => void) => void };
}

async function readEntryRecursive(entry: WebkitEntry, prefix: string): Promise<PreparedUploadFile[]> {
  if (IGNORED_SEGMENTS.has(entry.name)) return [];
  if (entry.isFile && entry.file) {
    const file = await new Promise<File>((resolve, reject) =>
      entry.file!(resolve, reject)
    );
    const relPath = normalizeRelPath(prefix ? `${prefix}/${entry.name}` : entry.name);
    if (!relPath) return [];
    const ab = await file.arrayBuffer();
    const u8 = new Uint8Array(ab);
    return [{ path: relPath, bytes: u8, size: u8.byteLength }];
  }
  if (entry.isDirectory && entry.createReader) {
    const reader = entry.createReader();
    const out: PreparedUploadFile[] = [];
    const nextPrefix = prefix ? `${prefix}/${entry.name}` : entry.name;
    while (true) {
      const batch = await new Promise<WebkitEntry[]>((resolve) => reader.readEntries(resolve));
      if (batch.length === 0) break;
      for (const child of batch) {
        out.push(...(await readEntryRecursive(child, nextPrefix)));
      }
    }
    return out;
  }
  return [];
}

/** Collects files and recursively traverses dropped folders (and extracts a single dropped `.zip`). */
export async function prepareFilesFromDataTransfer(
  dt: DataTransfer
): Promise<PreparedUploadFile[]> {
  const items = Array.from(dt.items ?? []);
  const entries: WebkitEntry[] = [];
  for (const it of items) {
    const raw = it.webkitGetAsEntry?.() as unknown as WebkitEntry | null | undefined;
    if (raw) entries.push(raw);
  }

  if (entries.length === 1 && entries[0].isFile && entries[0].name.toLowerCase().endsWith(".zip")) {
    const f = dt.files[0];
    if (f) return extractZipFile(f);
  }

  if (entries.length > 0 && entries.some((e) => e.isDirectory)) {
    const out: PreparedUploadFile[] = [];
    for (const entry of entries) {
      out.push(...(await readEntryRecursive(entry, "")));
    }
    return entries.length === 1 && entries[0].isDirectory ? stripCommonTopFolder(out) : out;
  }

  return prepareFilesFromFileList(dt.files, { stripTopFolder: false, extractZips: true });
}

/** Splits prepared files into safe upload batches respecting server limits. */
export function batchUploadFiles(
  files: PreparedUploadFile[],
  maxFilesPerBatch = 200,
  maxBytesPerBatch = 20 * 1024 * 1024
): UploadedProjectFile[][] {
  const batches: UploadedProjectFile[][] = [];
  let current: UploadedProjectFile[] = [];
  let currentBytes = 0;

  for (const f of files) {
    if (
      current.length > 0 &&
      (current.length >= maxFilesPerBatch || currentBytes + f.size > maxBytesPerBatch)
    ) {
      batches.push(current);
      current = [];
      currentBytes = 0;
    }
    current.push({
      path: f.path,
      content_base64: uint8ToBase64(f.bytes),
    });
    currentBytes += f.size;
  }
  if (current.length > 0) {
    batches.push(current);
  }
  return batches;
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}
