import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useAnchoredPopover } from '../useAnchoredPopover';
import { periodLabel, todayMonth } from './types';

const months = Array.from({ length: 12 }, (_, index) => String(index + 1).padStart(2, '0'));

export function MonthSelect({ value, onChange, label = '统计月份', emptyLabel, centered = false }: {
  value: string; onChange: (month: string) => void; label?: string; emptyLabel?: string; centered?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [year, setYear] = useState('');
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const yearField = useRef<HTMLInputElement>(null);
  const position = useAnchoredPopover(open, trigger, panel, emptyLabel ? 258 : 220, centered ? 'center' : 'start');
  const validYear = /^[1-9]\d{3}$/.test(year) && Number(year) >= 1900;

  function toggle() {
    if (!open) setYear((value || todayMonth()).slice(0, 4));
    setOpen(!open);
  }

  function closeAndFocus() {
    setOpen(false);
    trigger.current?.focus({ preventScroll: true });
  }

  function choose(month: string) {
    onChange(month);
    closeAndFocus();
  }

  useLayoutEffect(() => {
    if (open) yearField.current?.focus({ preventScroll: true });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && !panel.current?.contains(event.target) && !trigger.current?.contains(event.target)) setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    return () => document.removeEventListener('pointerdown', outside);
  }, [open]);

  return <div className={`wb-month-select${centered ? ' wb-month-centered' : ''}`}>
    <button type="button" className="wb-month-trigger" ref={trigger} aria-label={`${label}，${value ? periodLabel(value) : emptyLabel}`}
      aria-haspopup="dialog" aria-expanded={open} aria-controls={open ? id : undefined} onClick={toggle}>
      <span>{value ? periodLabel(value) : emptyLabel}</span>
      <svg viewBox="0 0 20 20" aria-hidden="true"><rect x="3" y="4.5" width="14" height="13" rx="2.5" /><path d="M3 8.5h14M7 2.5v4M13 2.5v4M7 11.5h.01M10 11.5h.01M13 11.5h.01M7 14.5h.01M10 14.5h.01M13 14.5h.01" /></svg>
    </button>
    {open && createPortal(<div className="record-select-popover wb-month-popover" style={position} ref={panel}
      role="dialog" id={id} aria-label={label} onKeyDown={event => {
        if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); closeAndFocus(); }
      }} onBlur={event => {
        if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget) && event.relatedTarget !== trigger.current) setOpen(false);
      }}>
      <div className="wb-year-step">
        <button type="button" aria-label="上一年" disabled={!validYear || year === '1900'} onClick={() => setYear(String(Number(year) - 1))}>‹</button>
        <input type="text" inputMode="numeric" maxLength={4} ref={yearField} aria-label="年份"
          aria-invalid={!validYear} title="输入 1900 到 9999 之间的年份" value={year}
          onChange={event => setYear(event.target.value.replace(/\D/g, ''))} />
        <button type="button" aria-label="下一年" disabled={!validYear || year === '9999'} onClick={() => setYear(String(Number(year) + 1))}>›</button>
      </div>
      <div className="wb-month-options">
        {months.map(month => {
          const period = `${year}-${month}`;
          return <button key={month} type="button" disabled={!validYear} aria-pressed={value === period}
            onClick={() => choose(period)}>{Number(month)} 月</button>;
        })}
      </div>
      {emptyLabel && <button className="wb-month-clear" type="button" aria-pressed={!value} onClick={() => choose('')}>{emptyLabel}</button>}
    </div>, trigger.current?.closest('dialog') ?? document.body)}
  </div>;
}
