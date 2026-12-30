import { quotaPercent, quotaWindowStale, remainingQuota } from './quota';
import { useState } from 'react';
import { networkErrorName } from './notifications';
import { proxyNames } from './network-types';
import { ContinuityDetails, requestSelectionText } from './AccountRouting';
import './pool-telemetry.css';
import { RequestRecords, type HistoryIndex } from './RequestRecords';

export type Tokens = { inputTokens: number; outputTokens: number; totalTokens: number; cachedTokens: number | null; reasoningTokens: number | null };
export type WindowQuota = { fusionObservedAt?: number; fusionSource?: string; used_percent?: number; reset_at?: number; limit_window_seconds?: number };
export type Account = { id: string; available: boolean; email: string; state: string; cooldownUntil: number; planLabel: string; quota: { rateLimit?: { primary_window?: WindowQuota; secondary_window?: WindowQuota }; planType?: string; updatedAt: number; subscription?: { expiresAt: number; checkedAt: number | null } | null } | null; quotaError: string | null; quotaRefreshing?: boolean };
export type Usage = { account: string; requests: number; measuredRequests: number; tokens: Tokens; days: { day: number; totalTokens: number }[] };
export type Transport = {requestBytes:number|null;responseBytes:number;outputEventObserved:boolean;toolCallObserved:boolean;reconnectStarted:boolean;reconnectRecovered:boolean;attempts:{elapsedMs:number;result:string;networkErrorKind:string|null;bodyBytesYielded:number;bodyFirstYieldMs:number|null;bodyLastYieldMs:number|null}[]};
type ContinuityEvidence = {
  blocker?: string | null;
  checkpoint?: string | null;
  toolsPaired?: boolean | null;
  verifiedItems: number;
  prior?: { requestId: string; cancelled: boolean; outputObserved: boolean; toolObserved: boolean; terminalReceived: boolean } | null;
};
export type Log = { id: string; at: number; account: string | null; conversationKey?: string | null; startedAt?: number | null; requestedModel?: string | null; responseModel?: string | null; operation: string; status: string; elapsedMs: number; advice: string; usage?: Tokens | null; diagnostic?: { continuity?: ContinuityEvidence | null; recurringTransportFailure?: boolean; routeAction?: string | null; routing?: string | null; selection?: string | null; quotaDecision?: { policy: string; lowQuotaHandoff: boolean; reservePercent: number; remainingPercent: number | null; backupAvailable: boolean } | null; rollover?: { fromAccount: string; toAccount: string; reason: string; attempts: number; elapsedMs: number; completed: boolean; remainingPercent?: number | null } | null; appVersion: string; upstreamStatus: number | null; responseType: string | null; detectedResponseType?: string | null; failureStage: string | null; networkErrorKind?: string | null; proxySource: string; details?:{origin?:string|null;terminalEvent:string|null;upstreamFailure:string|null}|null; execution?:{transport?:Transport|null;localHttpStatus:number|null;upstreamAttempted:boolean;headersReceived?:boolean;firstByteReceived?:boolean;firstByteMs?:number|null;terminalReceived?:boolean;ingressQueueMs?:number|null;queueMs:number|null}|null } | null };
const number = (n: number) => n.toLocaleString('zh-CN');
const date = (n: number) => new Date(n * 1000).toLocaleString('zh-CN', { hour12: false });
export function PoolTelemetry({ accounts, usage, currentAccountId, index, selection, onSelectionChange, active = true }: { accounts: Account[]; usage: Usage[]; logs?: Log[]; currentAccountId?: string | null; index: HistoryIndex; selection: string; onSelectionChange: (value: string)=>void; active?: boolean }) {
  const [tab, setTab] = useState<'overview' | 'tokens' | 'requests'>('requests');
  const available = accounts.filter(a => a.available).length;
  const total = usage.reduce((n, u) => n + u.tokens.totalTokens, 0);
  const measured = usage.reduce((n, u) => n + u.measuredRequests, 0);
  const requests = usage.reduce((n, u) => n + u.requests, 0);
  return <div className="pool-telemetry">
    <div className="pool-popover" role="region" aria-label="账号池详情">
      <div className="pool-panel-head"><strong>账号池</strong><span>本机统计</span></div>
      <div className="pool-tabs" role="group" aria-label="详情分类"><button aria-pressed={tab === 'overview'} onClick={() => setTab('overview')}>账号与额度</button><button aria-pressed={tab === 'tokens'} onClick={() => setTab('tokens')}>Token</button><button aria-pressed={tab === 'requests'} onClick={() => setTab('requests')}>对话请求</button></div>
      <div className="pool-panel-body">
        {tab === 'overview' ? <>
          <div className="pool-metrics"><div><span>累计 Token</span><b>{measured ? number(total) : '—'}</b></div><div><span>可用 / 全部账号</span><b>{available} / {accounts.length}</b></div><div><span>返回用量的请求</span><b>{measured} / {requests}</b></div></div>
          <p className="pool-note">仅统计经过账号池的请求；缺失用量不计为零。套餐额度为查询快照，不能换算为 Token 余额。</p>
          {accounts.length === 0 && <p className="pool-empty">尚未添加账号，请在账号控制台登录。</p>}
          {accounts.map((a, i) => { const u = usage.find(u => u.account === a.id); const state = a.state === 'ready' ? (a.cooldownUntil > Date.now() / 1000 ? '冷却中' : a.available ? '可用' : '暂不可调度') : a.state === 'paused' ? '已暂停' : a.state === 'deleting' ? '移除未完成' : '需重新授权'; return <article className="pool-account" key={a.id}>
            <div className="pool-account-title"><strong>账号 {i + 1}{a.id === currentAccountId ? ' · 当前显示账号' : ''}</strong><span>{a.planLabel || '套餐未知'} · {state}</span></div>
            <div className="pool-quota-row">{(['primary_window', 'secondary_window'] as const).map((key, j) => { const q = a.quota?.rateLimit?.[key]; const value = remainingQuota(q); const seconds = q?.limit_window_seconds; return <div key={key}><span>{seconds ? `${seconds >= 86400 ? `${Math.round(seconds / 86400)} 天` : `${Math.round(seconds / 3600)} 小时`}周期` : `周期 ${j + 1}`}<b>{value === null ? '待查询' : `${quotaPercent(value)} ${quotaWindowStale(a, q) ? '上次数据' : '剩余'}`}</b></span><div className="pool-meter"><i style={{ width: `${value ?? 0}%` }} /></div><small>{q?.reset_at ? `${date(q.reset_at)} 重置` : '重置时间未知'}</small></div>; })}</div>
            <p className="pool-note">{a.quota ? `快照 ${date(a.quota.updatedAt)}` : '暂无额度快照'}{a.quotaError ? ' · 最近查询失败，保留上次数据' : ''}</p>
            <div className="pool-token-line">输入 {u?.measuredRequests ? number(u.tokens.inputTokens) : '—'} · 输出 {u?.measuredRequests ? number(u.tokens.outputTokens) : '—'} · 总计 {u?.measuredRequests ? number(u.tokens.totalTokens) : '—'}</div>
          </article>; })}
        </> : tab === 'tokens' ? <><div className="pool-metrics"><div><span>输入 Token</span><b>{measured ? number(usage.reduce((n,u) => n+u.tokens.inputTokens,0)) : '—'}</b></div><div><span>输出 Token</span><b>{measured ? number(usage.reduce((n,u) => n+u.tokens.outputTokens,0)) : '—'}</b></div><div><span>累计 Token</span><b>{measured ? number(total) : '—'}</b></div></div>{accounts.map((a,i) => { const u=usage.find(u=>u.account===a.id); return <article className="pool-account" key={a.id}><strong>账号 {i+1}</strong><p className="pool-token-line">输入 {u?.measuredRequests ? number(u.tokens.inputTokens) : '—'} · 输出 {u?.measuredRequests ? number(u.tokens.outputTokens) : '—'} · 总计 {u?.measuredRequests ? number(u.tokens.totalTokens) : '—'}</p><p className="pool-token-line">缓存 {u?.tokens.cachedTokens == null ? '未提供' : number(u.tokens.cachedTokens)} · 推理 {u?.tokens.reasoningTokens == null ? '未提供' : number(u.tokens.reasoningTokens)}</p></article>; })}<p className="pool-note">缓存包含在输入中，推理包含在输出中；缺失明细不计为零。仅统计经过账号池的已上报用量。</p></> : null}
        <div hidden={tab!=='requests'}><RequestRecords accounts={accounts} index={index} selection={selection} onSelectionChange={onSelectionChange} active={active && tab==='requests'}/></div>
      </div>
    </div>
  </div>;
}

export function LogDiagnostic({ log }: { log: Log }) {
  const d = log.diagnostic;
  if (!d) return <p className="subtle">历史日志 · 未采集版本与上游分类，无法确认原因</p>;
  const mime: Record<string, string> = { sse: 'SSE 事件流', html: 'HTML 网页', json: 'JSON', missing: '未提供 Content-Type', other: '其他' };
  const responseType = d.detectedResponseType
    ? `${mime[d.detectedResponseType] || '未知'}（内容已识别）`
    : d.responseType && d.responseType !== 'missing' && d.responseType !== 'other'
      ? `${mime[d.responseType] || '未知'}（响应头声明）`
      : d.upstreamStatus == null ? '未收到响应' : '未识别';
  const stage: Record<string, string> = { ingress_queue:'入口排队',upload:'读取请求正文',request_validation:'请求格式校验',queue: '等待账号名额', proxy_resolution: '读取代理配置', connect: '建立连接', response_headers: '发送请求或等待响应头', response_read: '读取响应', event_validation: '事件校验', upstream_rejected: '上游拒绝', cancelled: '客户端取消', service_stopped: '服务停止', unknown: '未确认' };
  const terminal:Record<string,string>={completed:'完成',failed:'失败',incomplete:'未完成',error:'错误事件'};
  const cause:Record<string,string>={authorization:'授权被拒绝',rate_limit:'限流或额度限制',server:'上游服务错误',max_output_tokens:'达到输出 Token 限制',content_filter:'内容过滤',unknown:'未确认'};
  const routeActions: Record<string, string> = {
    recheck: '已安排复核当前节点，通用测速与实际业务分开记录。',
    prefer_backup: '连续传输失败，优先为后续请求复核备用节点。是否已切换请查看当前连接。',
    fixed: '已安排复核固定节点，保持手动选择。',
    no_backup: '当前范围暂无合适的备用节点，已安排复核原节点。',
    previous_node: '故障来自先前使用的节点，当前选择保持不变。',
    automatic_route: '下次新请求会重新读取系统代理和环境配置。',
  };
  return <div className="subtle"><dl><dt>账号选用依据</dt><dd>{requestSelectionText(log)}</dd>
    <ContinuityDetails log={log} />
    {(!d.continuity || log.status !== 'success') && <>
      <dt>故障类别</dt><dd>{({local:"本机处理",transport:"网络传输",upstream_service:"上游服务",account:"账号授权或额度",unknown:"未确认"} as Record<string,string>)[d.details?.origin || "unknown"]}</dd>
      <dt>失败阶段</dt><dd>{d.continuity?.prior ? '防止重复执行' : d.failureStage ? stage[d.failureStage] || '未确认' : '未提供'}</dd>
      {!d.continuity?.prior && <><dt>网络错误分类</dt><dd>{d.networkErrorKind ? networkErrorName(d.networkErrorKind) : '未提供'}</dd></>}
    </>}
    <dt>本机 HTTP</dt><dd>{d.execution?.localHttpStatus ?? '未采集'}</dd>
    <dt>上游尝试</dt><dd>{d.failureStage === 'connect' ? '已尝试建连，业务请求尚未发送' : d.execution ? d.execution.upstreamAttempted ? '已尝试，执行结果以事件为准' : '未发送' : '未采集'}</dd>
    {!d.continuity?.prior && <>
      <dt>上游 HTTP</dt><dd>{d.upstreamStatus ?? '未收到'}</dd>
      <dt>终止事件</dt><dd>{d.details?.terminalEvent ? terminal[d.details.terminalEvent] || '未确认' : log.operation === 'responses' && log.status === 'success' && d.execution?.terminalReceived ? '完成' : '未采集'}</dd>
      {log.status !== 'success' && <><dt>上游失败原因</dt><dd>{d.details?.upstreamFailure ? cause[d.details.upstreamFailure] || '未确认' : '未采集'}</dd></>}
      <dt>响应类型</dt><dd>{responseType}</dd>
      <dt>响应头声明</dt><dd>{d.responseType ? mime[d.responseType] || '未知' : d.upstreamStatus == null ? '未收到' : '未采集'}</dd>
      <dt>代理配置来源</dt><dd>{proxyNames[d.proxySource] || '未确认'}</dd>
      {d.execution?.upstreamAttempted && <><dt>响应进度</dt><dd>{[
        d.execution.headersReceived ? '收到响应头' : d.execution.headersReceived === false ? '未收到响应头' : null,
        d.execution.firstByteMs != null ? `首字节 ${d.execution.firstByteMs} ms` : d.execution.firstByteReceived ? '收到正文' : null,
        d.execution.terminalReceived ? '收到终态' : d.execution.terminalReceived === false ? '未确认终态' : null,
      ].filter(Boolean).join(' · ') || '未采集'}</dd></>}
      {d.routeAction && routeActions[d.routeAction] && <><dt>网络处理</dt><dd>{routeActions[d.routeAction]}
        {d.failureStage === 'connect' ? '本次业务未发出。' : '执行状态未确认，未自动重发，请核对原任务。'}</dd></>}
    </>}
    <dt>Fusion 版本</dt><dd>{d.appVersion || '未知'}</dd></dl>
    {d.recurringTransportFailure && <p>同一代理配置在 60 秒内有多次请求失败。</p>}
    {!d.continuity?.prior && <>{d.execution?.transport && <TransportDetails value={d.execution.transport} />}<p className="subtle">响应类型优先显示内容识别结果，响应头声明单独保留。代理来源不代表已证实其远端出口。旧记录不补推内容类型或网络错误分类。</p></>}</div>;
}

function TransportDetails({value:t}:{value:Transport}) {
  const results:Record<string,string>={headers:'收到响应头',connect_failure:'发送前建连失败',send_failure:'发送阶段失败',cancelled:'已取消',deadline:'达到截止时间'};
  const retry = t.attempts.length > 1
    ? t.reconnectRecovered ? ' · 重连后收到响应头' : ' · 已重连一次'
    : t.reconnectStarted ? ' · 重连前已结束' : '';
  return <details>
    <summary>传输过程 · {t.attempts.length} 次尝试{retry}</summary>
    <p>请求 {t.requestBytes ?? '未知'} 字节 · 已收到 {t.responseBytes} 字节 · 输出事件{t.outputEventObserved ? '已出现' : '未观察到'} · 工具调用{t.toolCallObserved ? '已出现' : '未观察到'}</p>
    <ol>{t.attempts.map((a, i) => <li key={i}>
      {results[a.result] || '未确认'} · {a.elapsedMs} ms
      {a.networkErrorKind && <> · {networkErrorName(a.networkErrorKind)}</>}
      <br />交给 HTTP 层 {a.bodyBytesYielded} 字节
      {a.bodyFirstYieldMs != null && <> · 首次 {a.bodyFirstYieldMs} ms</>}
      {a.bodyLastYieldMs != null && <> · 最后 {a.bodyLastYieldMs} ms</>}
    </li>)}</ol>
    <p>交付量记录本机 HTTP 层取走的数据，远端接收进度未知。耗时包含建连、发送和等待响应。</p>
  </details>;
}
