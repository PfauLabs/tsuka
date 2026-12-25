import { log } from "./lib.js";

interface Upload {
  name: string;
  size: number;
  parts: string[];
}

export function finish(upload: Upload, limit: number): void {
  if (upload.size > limit) {
    throw new Error("too large");
  }
  const parts = upload.parts.filter((part) => part.length > 0).map((part) => part.trim());
  log(`${upload.name} is there with ${parts.join("/")}`, parts.length * upload.size);
}

export function retry(uploads: Upload[], queued: Upload): void {
  for (const upload of uploads.filter((known) => known.name === queued.name)) {
    const parts = upload.parts.filter((part) => part.length > 0).map((part) => part.trim());
    log(`${queued.name} is there with ${parts.join("/")}`, parts.length * upload.size);
  }
}
