import { useLayoutEffect, useState, type CSSProperties, type RefObject } from 'react';

export function useAnchoredPopover(
  open: boolean,
  trigger: RefObject<HTMLElement | null>,
  panel: RefObject<HTMLElement | null>,
  height: number,
  align: 'start' | 'center' | 'end',
  minWidth = 260,
) {
  const [position, setPosition] = useState<CSSProperties>({});
  useLayoutEffect(() => {
    if (!open) return;
    const place = (event?: Event) => {
      if (!trigger.current || (event?.target instanceof Node && panel.current?.contains(event.target))) return;
      const anchor = trigger.current.getBoundingClientRect();
      const below = window.innerHeight - anchor.bottom - 18;
      const above = anchor.top - 18;
      const upwards = below < height && above > below;
      const maxHeight = Math.max(0, Math.min(height, upwards ? above : below));
      const width = Math.min(Math.max(anchor.width, minWidth), window.innerWidth - 24);
      const left = align === 'start' ? anchor.left : align === 'center'
        ? anchor.left + (anchor.width - width) / 2 : anchor.right - width;
      setPosition({
        left: Math.max(12, Math.min(left, window.innerWidth - width - 12)),
        top: upwards ? anchor.top - maxHeight - 6 : anchor.bottom + 6,
        width,
        maxHeight,
      });
    };
    place();
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, { capture: true, passive: true });
    return () => {
      window.removeEventListener('resize', place);
      window.removeEventListener('scroll', place, true);
    };
  }, [open, trigger, panel, height, align, minWidth]);
  return position;
}
