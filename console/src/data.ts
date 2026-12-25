/** Reading the server from a screen. */
import { useEffect, useState } from "react";
import { getAll, get } from "./api.ts";

export interface Resource<T> {
  data: T | undefined;
  error: unknown;
  loading: boolean;
  reload: () => void;
}

function useLoad<T>(key: string | null, load: () => Promise<T>, every?: number): Resource<T> {
  const [state, setState] = useState<{ key: string | null; data?: T; error?: unknown }>({ key: null });
  const [turn, setTurn] = useState(0);

  // Reads from the server, a system outside React: nothing here can be derived from props.
  useEffect(() => {
    if (key === null) return;
    let live = true;
    const read = () =>
      load().then(
        (data) => live && setState({ key, data }),
        (error: unknown) => live && setState((old) => (old.key === key && old.data !== undefined ? old : { key, error })),
      );
    void read();
    const timer = every ? window.setInterval(() => document.visibilityState === "visible" && void read(), every) : undefined;
    return () => {
      live = false;
      if (timer) window.clearInterval(timer);
    };
    // `load` follows `key`: listing it would read again on every draw.
  }, [key, turn, every]);

  const same = state.key === key;
  return {
    data: same ? state.data : undefined,
    error: same ? state.error : undefined,
    loading: key !== null && (!same || (state.data === undefined && state.error === undefined)),
    reload: () => setTurn((value) => value + 1),
  };
}

/** One JSON document. `every` reads it again while the tab is visible. */
export const useResource = <T>(path: string | null, every?: number): Resource<T> => useLoad(path, () => get<T>(path as string), every);

/** Every item of a paginated list. */
export const useList = <T>(path: string | null, every?: number): Resource<T[]> => useLoad(path, () => getAll<T>(path as string), every);

/** Several reads shown together. `key` changes when what they read changes. */
export const useCombined = <T>(key: string | null, load: () => Promise<T>, every?: number): Resource<T> => useLoad(key, load, every);
