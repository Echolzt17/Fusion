import { Fragment, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import './priority-selector.css';
import type { Log } from './PoolTelemetry';

export type SelectionPolicy = 'auto' | 'subscription_desc' | 'subscription_asc' | 'quota_desc' | 'quota_asc';
export type SchedulingStatus = { policy: SelectionPolicy; lowQuotaHandoff: boolean; preferredAccountId: string | null; currentAccountId: string | null; recentBusinessRequest?: Log | null };
const options: { value: SelectionPolicy; label: string; detail: string }[] = [
  { value: 'auto', label: '自动', detail: '新聊天综合考虑剩余额度和并发负载' },
  { value: 'subscription_desc', label: '高订阅优先', detail: '优先使用官方订阅档位较高的账号' },
  { value: 'subscription_asc', label: '低订阅优先', detail: '优先使用官方订阅档位较低的账号' },
  { value: 'quota_desc', label: '高额度优先', detail: '优先使用剩余比例较高的账号' },
  { value: 'quota_asc', label: '低额度优先', detail: '优先使用剩余比例较低的账号' },
];
export function PrioritySelector({ value, lowQuotaHandoff = true, disabled, onChange, onHandoff }: {
  value: SelectionPolicy; lowQuotaHandoff: boolean; disabled: boolean;
  onChange: (value: SelectionPolicy) => Promise<boolean>;
  onHandoff: (enabled: boolean) => Promise<boolean>;
}) {
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveFailed, setSaveFailed] = useState(false);
  const [position, setPosition] = useState({ top: 0, left: 0, width: 280, maxHeight: 480 });
  const button = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const restoreFocus = useRef(false);
  const applying = useRef(false);
  const id = useId();
  const selected = options.find(o => o.value === value) ?? options[0];
  function close(focus = false) { restoreFocus.current = focus; setOpen(false); setSaveFailed(false); }
  useEffect(() => {
    if (!open && !saving && !disabled && restoreFocus.current) {
      restoreFocus.current = false; button.current?.focus();
    }
  }, [open, saving, disabled]);
  const handoffSwitch = useRef<HTMLButtonElement>(null);
  const focusSwitch = useRef(false);
  async function apply(policy?: SelectionPolicy) {
    if (applying.current || disabled) return;
    applying.current = true; setSaving(true);
    focusSwitch.current = policy === undefined;
    try {
      const saved = policy === undefined ? await onHandoff(!lowQuotaHandoff) : await onChange(policy);
      setSaveFailed(!saved);
    }
    finally { applying.current = false; setSaving(false); }
  }
  useLayoutEffect(() => {
    if (!open) return;
    const place = () => {
      const anchor = button.current!.getBoundingClientRect();
      const width = Math.min(334, window.innerWidth - 24);
      const height = Math.min(488, window.innerHeight - 80);
      const top = anchor.bottom + height + 10 > window.innerHeight && anchor.top > height
        ? anchor.top - height - 8 : Math.min(anchor.bottom + 8, window.innerHeight - height - 12);
      setPosition({ top: Math.max(44, top), left: Math.max(12, Math.min(anchor.right - width, window.innerWidth - width - 12)), width, maxHeight: height });
    };
    place();
    window.addEventListener('resize', place);
    window.addEventListener('scroll', place, true);
    return () => { window.removeEventListener('resize', place); window.removeEventListener('scroll', place, true); };
  }, [open, value, disabled, saving]);
  useEffect(() => {
    if (!open) focusSwitch.current = false;
    if (open && !saving && !disabled) {
      if (focusSwitch.current) handoffSwitch.current?.focus();
      else panel.current?.querySelector<HTMLInputElement>('input:checked')?.focus();
    }
  }, [open, saving, disabled]);
  useEffect(() => {
    if (!open) return;
    panel.current?.querySelector<HTMLInputElement>('input:checked')?.focus();
    const outside = (event: PointerEvent) => {
      if (!panel.current?.contains(event.target as Node) && !button.current?.contains(event.target as Node)) close();
    };
    const escape = (event: KeyboardEvent) => { if (event.key === 'Escape') { event.preventDefault(); close(true); } };
    document.addEventListener('pointerdown', outside);
    document.addEventListener('keydown', escape);
    return () => { document.removeEventListener('pointerdown', outside); document.removeEventListener('keydown', escape); };
  }, [open]);
  return <>
    <button className={'priority-trigger ' + (open ? 'expanded' : '')} ref={button} disabled={disabled || saving} aria-expanded={open} aria-haspopup="dialog" aria-controls={open ? id : undefined} onClick={() => open ? close() : setOpen(true)} onKeyDown={e => { if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); setOpen(true); } }}>
      <svg className="priority-icon" viewBox="0 0 20 20" aria-hidden="true"><path d="M3 5h14M6 10h11M9 15h8" /><circle cx="3" cy="10" r="1" /><circle cx="6" cy="15" r="1" /></svg>
      <span>优先使用 <span className="priority-separator">·</span> <strong>{selected.label}</strong></span><svg className="priority-chevron" viewBox="0 0 16 16" aria-hidden="true"><path d="m4 6 4 4 4-4" /></svg>
    </button>
    {open && createPortal(<div className="priority-popover" id={id} ref={panel} style={position} role="dialog" aria-label="优先使用策略" onBlur={event => { if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget as Node) && !button.current?.contains(event.relatedTarget as Node)) close(); }}>
      <div className="priority-options radio-container" role="radiogroup" aria-label="账号优先规则" aria-busy={saving}>
        {options.map(option => <Fragment key={option.value}>
          <input id={`${id}-${option.value}`} type="radio" name={id} value={option.value} checked={value === option.value} disabled={disabled || saving} onClick={() => { if (value === option.value) void apply(option.value); }} onChange={() => void apply(option.value)} />
          <label className="priority-option" htmlFor={`${id}-${option.value}`}><span className="priority-copy"><strong>{option.label}</strong><small>{option.detail}</small></span><span className="priority-check" aria-hidden="true">✓</span></label>
        </Fragment>)}
        <div className="glider-container" aria-hidden="true"><div className="glider" /></div>
      </div>
      <div className="handoff-setting">
        <button ref={handoffSwitch} type="button" role="switch" aria-label="低额度接力" aria-checked={lowQuotaHandoff}
          aria-describedby={id + '-handoff'} disabled={disabled || saving} onClick={() => void apply()}>
          <strong>低额度接力</strong><span>剩余 ≤ 5%</span><i aria-hidden="true" />
        </button>
        {saveFailed && <p className="warning-text" role="alert">设置未保存，请重试或在通知中心查看原因。</p>}
        <p id={id + '-handoff'}>{lowQuotaHandoff
          ? '原账号余量不超过 5% 时，下一步优先交给余量超过 5% 的空闲账号。'
          : '不提前换号。原账号额度耗尽或不可用时，仍会尝试接力。'}</p>
        <p>仅限历史完整可读、工具结果齐全的请求。密文和账号专属引用仍由原账号处理。</p>
      </div>
    </div>, document.body)}
  </>;
}
