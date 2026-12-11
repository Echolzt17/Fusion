import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ActionButton, AccountTool, PoolPrinter } from './Controls';
import { LaunchButton } from './LaunchButton';
import { Modal } from './Modal';
import type { WorkspacePage } from './api-types';
import './doubao.css';
import { Quota } from './AccountQuota';

type QuotaWindow = {section:string;group:string;windowType:number;usedPercent:number|null;lessThanOnePercent:boolean;usedAmount:string|null;totalAmount:string|null;resetAt:number|null;exhausted:boolean;unlimited:boolean};
type Routing = 'preferred' | 'quota' | 'latency';
type Action = 'add' | 'open' | 'verify' | 'use' | 'start' | 'stop' | 'pause' | 'resume' | 'remove' | 'setRouting' | 'route';
type Account = { id: string; name: string; paused: boolean; verifiedAt: number | null; opened: boolean; bindingError?: string | null; loginRequired?: boolean; quota?:{updatedAt:number;responseMs?:number|null;remaining:string|null;windows:QuotaWindow[]}|null;quotaError?:string|null };
type Status = { accounts: Account[]; preferred: string | null; active: string | null; pendingStart?: string | null; running: boolean; openedCount: number; routing: Routing };
export function DoubaoPoolWorkspace({ page, onStatus, disabled = false }: {
  page: WorkspacePage; onStatus: (count: number, running: boolean) => void; disabled?: boolean;
}) {
  const [status, setStatus] = useState<Status | null>(null);
  const client = 'native';
  const [refreshing,setRefreshing]=useState<Record<string,boolean>>({});
  const [error, setError] = useState('');
  const attemptedSwitch = useRef<{ previous: string | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState('');
  const [removing, setRemoving] = useState<Account | null>(null);
  const mounted = useRef(false), reading = useRef(false), operating = useRef(false), revision = useRef(0);
  const refresh = useCallback(async () => {
    if (reading.current || operating.current || document.hidden) return;
    reading.current = true; const version = revision.current;
    try {
      const next = await invoke<Status>('doubao_pool_status',{client});
      if (mounted.current && version === revision.current) {
        setStatus(next); onStatus(next.accounts.length, next.running);
        if (next.active && !next.pendingStart && attemptedSwitch.current && next.active !== attemptedSwitch.current.previous) {
          attemptedSwitch.current = null;
          setError('');
        }
      }
    } catch (e) { if (mounted.current && version === revision.current) setError(String(e)); }
    finally { reading.current = false; }
  }, [onStatus,client]);
  useEffect(() => {
    mounted.current = true; void refresh();
    const timer = window.setInterval(() => void refresh(), 3000);
    const visible = () => { if (!document.hidden) void refresh(); };
    document.addEventListener('visibilitychange', visible);
    return () => { mounted.current = false; revision.current++; clearInterval(timer); document.removeEventListener('visibilitychange', visible); };
  }, [refresh]);
  async function run(action: Action, id: string | null = null, value: string | null = null, routing: Routing | null = null): Promise<boolean> {
    if (operating.current || disabled) return false;
    operating.current = true; revision.current++; setBusy(true); setError('');
    attemptedSwitch.current = action === 'start' || action === 'route' ? { previous: status?.active ?? null } : null;
    try {
      await invoke('doubao_pool_action', { action, id, name: value, routing, client });
      if (mounted.current) { setAdding(false); setRemoving(null); }
      return true;
    } catch (e) { if (mounted.current) { setError(String(e)); if (action === 'add') setAdding(false); } return false; }
    finally {
      operating.current = false;
      if (mounted.current) { setBusy(false); await refresh(); }
    }
  }
  async function refreshQuota(id:string) {
    if(refreshing[id]||disabled)return;
    const version=revision.current;
    attemptedSwitch.current = null;
    setRefreshing(old=>({...old,[id]:true}));
    try{await invoke('doubao_pool_action',{action:'refresh',id,name:null,client});}
    catch(e){if(mounted.current&&version===revision.current)setError(String(e));}
    finally{if(mounted.current){setRefreshing(old=>({...old,[id]:false}));await refresh();}}
  }
  const accounts = status?.accounts ?? [];
  const working = busy || disabled;
  const canStart = accounts.some(a => !a.paused);
  const waiting = accounts.find(a => a.id === status?.pendingStart);
  const consumption = accounts.filter(a => a.quota).flatMap(a => a.quota!.windows.map((w, index) => ({ a, w, index })));
  return <div className="doubao-pool-workspace">
    {error && <section role="alert"><p>{error}</p><button disabled={working} onClick={() => { setError(''); void refresh(); }}>刷新状态</button></section>}
    {busy && <p role="status">正在处理豆包窗口…</p>}
    {page === 'accounts' && <div className="accounts-page">
      <div className="dashboard-summary"><section className="launch-panel"><div className="launch-copy">
        <h2>{status?.running ? '账号池已启动' : waiting ? '等待豆包登录确认' : '账号池未启动'}</h2>
        <div className="button-row"><LaunchButton label={busy ? '正在处理…' : status?.running ? '关闭账号池' : waiting ? '继续启动' : '启动账号池'} running={!!status?.running} transitioning={busy} failed={!!error} disabled={working || !status || !status.running && !canStart} onClick={() => void run(status?.running ? 'stop' : 'start')} /></div>
        <div className="button-row doubao-routing">
          <label>账号路由 <select value={status?.routing ?? 'preferred'} disabled={working || !status} onChange={event => void run('setRouting', null, null, event.target.value as Routing)}>
            <option value="preferred">首选账号</option>
            <option value="quota">剩余额度优先</option>
            <option value="latency">响应速度优先</option>
          </select></label>
          {status?.running && <button disabled={working} onClick={() => void run('route')}>按策略切换</button>}
        </div>
        {status?.routing === 'latency' && <small>按最近一次成功查询豆包额度接口的响应耗时排序。</small>}
        {status?.routing === 'quota' && <small>比较近 10 分钟内同类个人额度的剩余比例。</small>}
        {waiting ? <p role="status">{waiting.loginRequired
          ? `请在 ${waiting.name} 的官方窗口登录原账号，确认后自动选用。`
          : `正在核验 ${waiting.name} 的登录状态，核验成功后自动选用。`}</p>
          : !canStart && <p role="status">添加并登录豆包账号后即可启动。</p>}
      </div><PoolPrinter running={!!status?.running} /></section>
      <div className="overview-line"><span>已添加账号 <b>{accounts.length}</b></span><span>已打开窗口 <b>{status?.openedCount ?? '—'}</b></span><span>{'官方 Windows 客户端'}</span></div></div>
      <section className="doubao-consumption" aria-label="豆包额度消耗">
        <div className="section-head"><h2><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" aria-hidden="true"><path d="M4 3v17h17M8 16v-5m5 5V7m5 9V4" /></svg>额度消耗</h2><span className="subtle">官方订阅额度 · Token 未采集</span></div>
        {consumption.length ? <div className="doubao-consumption-grid">{consumption.map(({a,w,index}) => {
          const used = typeof w.usedPercent === 'number' && Number.isFinite(w.usedPercent) ? Math.max(0, Math.min(100, w.usedPercent)) : null;
          const label = `${a.name} · ${w.group || ({1:'5 小时',2:'7 天',3:'订阅总量',4:'月度'} as Record<number,string>)[w.windowType] || '订阅额度'}`;
          const stale = !!a.quotaError || !!a.bindingError || Date.now()/1000-a.quota!.updatedAt>600 || !!w.resetAt && w.resetAt<=Date.now()/1000;
          return <div key={`${a.id}-${index}`} className="doubao-consumption-item"><div><span>{label}</span><b>{w.unlimited ? '暂无上限' : used === null ? '消耗未知' : w.lessThanOnePercent ? '已用不足 1%' : `已用 ${used}%`}</b></div>
            <div className="meter" role="progressbar" aria-label={`${label}已用额度`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={used ?? undefined}><i style={{width:`${used ?? 0}%`}} /></div>
            <small>{stale ? '上次数据 · ' : ''}{w.usedAmount != null && w.totalAmount != null ? `已用 ${w.usedAmount} / ${w.totalAmount}` : '官方未提供消耗明细'}</small></div>;
        })}</div> : <p className="hint">{accounts.length ? '客户端登录绑定后自动查询额度，暂无官方消耗数据。' : '添加客户端账号并登录后，这里显示官方额度消耗。'}</p>}
      </section>
      <div className="accounts-section"><div className="section-head accounts-heading"><div><h2>我的账号 <span className="count">{accounts.length}</span></h2><p className="quota-refresh-note">在独立窗口登录和聊天，已有会话保留在原账号。</p></div>
        <ActionButton kind="add" className="primary" disabled={working} onClick={() => {setName('');setAdding(true);}}>添加账号</ActionButton></div>
        <div className="account-list">{accounts.map(a => <article key={a.id} className={'account' + (status?.active === a.id ? ' active-account' : '')}>
          <div className="account-banner"><span className="account-notch">豆包 / 账号</span><div className="account-tools">
            <AccountTool tool="refresh" title="刷新额度" aria-label={`刷新 ${a.name} 额度`} disabled={disabled||!!refreshing[a.id]||a.paused||!a.opened||!a.verifiedAt} onClick={()=>void refreshQuota(a.id)} />
            <AccountTool tool="auth" title="打开官方窗口" aria-label={`打开 ${a.name} 的官方窗口`} disabled={working} onClick={() => void run('open', a.id)} />
            <AccountTool tool={a.paused ? 'resume' : 'pause'} title={a.paused ? '恢复账号' : '暂停账号'} aria-label={`${a.paused ? '恢复' : '暂停'} ${a.name}`} disabled={working} onClick={() => void run(a.paused ? 'resume' : 'pause', a.id)} />
          </div></div>
          <div className="account-top"><div className="avatar">{a.name[0]}</div><div className="account-info"><h3>{a.name}</h3><span>{a.verifiedAt ? '独立客户端会话' : '等待登录绑定'}</span></div><span className={'badge' + (a.paused || !a.verifiedAt ? ' warning' : '')}>{a.paused ? '已暂停' : a.opened ? '窗口已打开' : '窗口已关闭'}</span></div>
          <div className="quota-meta">{a.bindingError && <span className="warning-text">绑定未确认：{a.bindingError}</span>}<span>{a.quota?.remaining!=null?`可用额度 ${a.quota.remaining}`:a.quota?.windows.length?'官方订阅额度':'额度未知'} · Token 未采集</span>{refreshing[a.id]&&<span role="status">正在刷新额度…</span>}{a.quota&&<time dateTime={new Date(a.quota.updatedAt*1000).toISOString()}>{new Date(a.quota.updatedAt*1000).toLocaleString('zh-CN',{hour12:false})}{a.quotaError?' · 上次数据':''}</time>}{a.quotaError&&<span className="warning-text">{a.quotaError}</span>}{a.verifiedAt && <time dateTime={new Date(a.verifiedAt * 1000).toISOString()}>上次登录检查 {new Date(a.verifiedAt * 1000).toLocaleString('zh-CN', {hour12:false})}</time>}</div>
          {!!a.quota?.windows.length&&<div className="quota-grid">{a.quota.windows.map((w,i)=><div key={i}>{w.unlimited?<div className="quota-window"><span>{w.group||'订阅额度'}</span><p>暂无上限</p></div>:<Quota data={{used_percent:w.usedPercent??undefined,reset_at:w.resetAt??undefined}} fallback={`${({personal:'个人',enterprise:'团队',package:'额度包',incentive:'赠送'} as Record<string,string>)[w.section]} · ${w.group||({1:'5 小时',2:'7 天',3:'订阅总量',4:'月度'} as Record<number,string>)[w.windowType]}`} stale={!!a.quotaError||Date.now()/1000-a.quota!.updatedAt>600}/ >}{w.usedAmount!=null&&w.totalAmount!=null&&<p className="quota-refresh-note">已用 {w.usedAmount} / {w.totalAmount}</p>}{w.lessThanOnePercent&&<p className="quota-refresh-note">已用不足 1%</p>}</div>)}</div>}
          {a.quota?.responseMs != null && <p className="quota-refresh-note">额度接口响应 {a.quota.responseMs} ms{a.quotaError || Date.now()/1000-a.quota.updatedAt>=600 ? ' · 上次数据' : ''}</p>}
          <div className="button-row"><button disabled={working} onClick={() => void run('open', a.id)}>打开官方客户端</button><button disabled={working || !a.opened} onClick={() => void run('verify', a.id)}>检查登录</button></div>
          <ActionButton kind="start" className="account-enable" disabled={working || a.paused} onClick={() => void run('use', a.id)}>{status?.active === a.id ? '打开当前账号' : '使用此账号'}</ActionButton>
          <div className="account-actions"><span className="quota-refresh-note">{status?.preferred === a.id ? '当前首选' : '独立登录'}</span><ActionButton kind="delete" disabled={working || a.opened} onClick={() => setRemoving(a)}>移除账号</ActionButton></div>
        </article>)}</div>
        {!accounts.length && <section className="empty"><h3>还没有豆包账号</h3><p>添加账号后，在新打开的{'官方客户端'}窗口自行登录，登录后将自动检查绑定，也可点击“检查登录”。已有豆包窗口的登录不会自动添加到这里。</p></section>}
      </div>
    </div>}
    {page === 'service' && <section><h2>豆包官方 Windows 客户端</h2><p>每个账号使用自己的本机数据目录。请在创建项目的账号窗口中查看豆包项目和聊天历史。</p><p>已验证的打开窗口每 10 分钟刷新额度，也可手动刷新。按策略切换会打开或切到对应账号窗口。</p><p>关闭账号池前请在豆包保存输入、等待生成结束并退出。</p></section>}
    {page === 'logs' && <section><h2>豆包请求记录</h2><p>{'官方客户端直接连接豆包，请求和 Token 用量未采集。'}</p></section>}
    {adding && <Modal label="添加豆包账号" busy={busy} onClose={() => setAdding(false)}><form className="modal small" onSubmit={e => {e.preventDefault();void run('add',null,name.trim());}}><h2>添加豆包账号</h2><label htmlFor="doubao-name">账号名称</label><input id="doubao-name" autoFocus maxLength={60} required value={name} onChange={e => setName(e.target.value)} /><p>{'将在独立的官方客户端窗口打开豆包，请自行登录。'}登录后自动检查绑定，也可返回手动检查。</p><div className="button-row"><button type="button" disabled={busy} onClick={() => setAdding(false)}>取消</button><button type="submit" disabled={working || !name.trim()}>添加并打开</button></div></form></Modal>}
    {removing && <Modal label="移除豆包账号" busy={busy} onClose={() => setRemoving(null)}><div className="modal small"><h2>移除 {removing.name}？</h2><p>会从 Fusion 移除账号卡。本机豆包数据目录保留，重新添加会创建新的目录。以后还要打开原账号的本机数据时，请选「暂停」。</p><div className="button-row"><button disabled={busy} onClick={() => setRemoving(null)}>取消</button><button disabled={working} onClick={() => void run('remove',removing.id)}>确认移除</button></div></div></Modal>}
  </div>;
}
