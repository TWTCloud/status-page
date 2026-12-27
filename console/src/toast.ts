import { createKumoToastManager } from "@cloudflare/kumo";
import { useState } from "react";
import { describe } from "./errors.ts";

export const toasts = createKumoToastManager();

export const announce = (title: string, description?: string): void => {
  toasts.add({ title, ...(description ? { description } : {}) });
};

export const announceError = (error: unknown): void => {
  toasts.add({ title: describe(error), variant: "error" });
};

/**
 * One server write at a time: `run` answers `true` when it succeeded, shows why otherwise,
 * and hands the error to `onError` for the fields.
 */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const run = async (write: () => Promise<unknown>, done?: string, onError?: (error: unknown) => void): Promise<boolean> => {
    setBusy(true);
    try {
      await write();
      if (done) announce(done);
      return true;
    } catch (error) {
      onError?.(error);
      announceError(error);
      return false;
    } finally {
      setBusy(false);
    }
  };
  return [busy, run] as const;
}
