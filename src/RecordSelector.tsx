import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { useAnchoredPopover } from './useAnchoredPopover';
import './record-selector.css';

type Option = { value: string; label: string; detail?: string };

export function RecordSelector({ label, value, options, onChange, closeOnSelect = false, align = 'end', triggerIcon, compact = false, required = false }: {
  label: string; value: string; options: Option[]; onChange: (value: string) => void; closeOnSelect?: boolean;
  align?: 'start' | 'end'; triggerIcon?: ReactNode; compact?: boolean; required?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const id = useId();
  const selected = Math.max(0, options.findIndex(option => option.value === value));
  const current = options.find(option => option.value === value);
  const position = useAnchoredPopover(open, trigger, panel, Math.min(options.length * (compact ? 36 : 52) + 18, 328), align, compact ? 160 : 260);

  function show() { setActive(selected); setOpen(true); }
  function choose(index: number) {
    const option = options[index];
    if (!option) return;
    setActive(index);
    if (option.value !== value) onChange(option.value);
    if (closeOnSelect) setOpen(false);
  }
  function keyDown(event: KeyboardEvent) {
    if (event.key === 'Escape' && open) {
      event.preventDefault(); event.stopPropagation(); setOpen(false);
    } else if (event.key === 'Tab') {
      setOpen(false);
    } else if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
      event.preventDefault();
      if (!open) { show(); return; }
      setActive(index => event.key === 'Home' ? 0 : event.key === 'End' ? options.length - 1 : Math.max(0, Math.min(options.length - 1, index + (event.key === 'ArrowDown' ? 1 : -1))));
    } else if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      if (open) choose(active); else show();
    }
  }

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!panel.current?.contains(event.target as Node) && !trigger.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    return () => document.removeEventListener('pointerdown', outside);
  }, [open]);

  useLayoutEffect(() => {
    if (!open) return;
    const option = list.current?.children[active] as HTMLElement | undefined;
    const viewport = panel.current;
    if (!option || !viewport) return;
    const optionRect = option.getBoundingClientRect();
    const panelRect = viewport.getBoundingClientRect();
    if (optionRect.top < panelRect.top) viewport.scrollTop -= panelRect.top - optionRect.top;
    else if (optionRect.bottom > panelRect.bottom) viewport.scrollTop += optionRect.bottom - panelRect.bottom;
  }, [open, active, position.maxHeight]);

  return <div className={`record-selector${compact ? ' record-selector-compact' : ''}`}>
    <button type="button" ref={trigger} className="record-select-trigger" role="combobox" aria-label={label} aria-required={required || undefined} aria-haspopup="listbox" aria-expanded={open} aria-controls={open ? id : undefined} aria-activedescendant={open ? `${id}-${active}` : undefined} onClick={() => open ? setOpen(false) : show()} onKeyDown={keyDown} onBlur={() => setOpen(false)}>
      <span>{current?.label || '已选条件暂无记录'}</span>{triggerIcon ?? <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m4 6 4 4 4-4" /></svg>}
    </button>
    {open && createPortal(<div className={`record-select-popover${compact ? ' record-select-popover-compact' : ''}`} ref={panel} style={position} onMouseDown={event => event.preventDefault()}>
      <div ref={list} id={id} role="listbox" aria-label={label} className="record-select-options" style={{ '--record-selected': closeOnSelect ? active : selected } as CSSProperties}>
        {options.map((option, index) => <div key={option.value} id={`${id}-${index}`} role="option" aria-selected={value === option.value} className={'record-select-option' + (active === index ? ' active' : '')} onPointerMove={() => { if (closeOnSelect) setActive(index); }} onClick={() => choose(index)}>
          <span className="record-select-copy"><strong>{option.label}</strong>{option.detail && <small>{option.detail}</small>}</span><span className="record-select-check" aria-hidden="true">✓</span>
        </div>)}
        <div className="record-select-track" aria-hidden="true"><div className="record-select-glider" /></div>
      </div>
    </div>, trigger.current?.closest('dialog') ?? document.body)}
  </div>;
}
