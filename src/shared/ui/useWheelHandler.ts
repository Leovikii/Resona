import { useCallback, useRef } from "react";

// React's delegated wheel listener is passive. Attach directly to the mounted element.
export function useWheelHandler(handler: (event: WheelEvent) => void) {
  const latest = useRef(handler);
  latest.current = handler;
  const attached = useRef<HTMLElement | null>(null);
  const dispatch = useCallback((event: WheelEvent) => latest.current(event), []);
  return useCallback((node: HTMLElement | null) => {
    attached.current?.removeEventListener("wheel", dispatch);
    attached.current = node;
    node?.addEventListener("wheel", dispatch, { passive: false });
  }, [dispatch]);
}
