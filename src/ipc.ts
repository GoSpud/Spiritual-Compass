import { invoke } from "@tauri-apps/api/core";

// Backend commands run concurrently, so two quick writes to the same row
// (an autosave, a font-size click) could otherwise land out of order and leave
// the older value saved. Writes sent through here run strictly one after another.
let queue: Promise<unknown> = Promise.resolve();

export function invokeSerial<T = void>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const run = queue.then(() => invoke<T>(cmd, args));
  // Keep the chain going even if this call fails.
  queue = run.catch(() => {});
  return run;
}
