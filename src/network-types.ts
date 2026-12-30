export const proxyNames: Record<string, string> = {
  managed_kernel: '内置代理', environment_configured: '环境变量代理',
  windows_static_configured: 'Windows 静态代理', windows_automatic_configured: 'Windows 自动代理',
  loopback_direct: '本机直连', external_direct: '外部直连', none_configured: '未配置代理（历史记录）',
};

export type BusinessSample = {
  at: number;
  source: string;
  outcome: 'completed' | 'connect_failed' | 'before_headers' | 'response_interrupted'
    | 'authorization' | 'rate_limit' | 'service_error' | 'rejected' | 'invalid_response';
  httpStatus: number | null;
  headersReceived: boolean;
  firstByteReceived: boolean;
  firstByteMs: number | null;
  reconnected: boolean;
  errorKind: string | null;
};

export type NetworkSettings = {
  enabled: boolean;
  mode: 'auto' | 'fixed';
  allowedRegions: string[];
  nodeOrder: string[];
  fixedNodeId: string | null;
  excludedNodeIds: string[];
  regionOverrides: Record<string, string>;
};

export type NodeView = {
  id: string;
  name: string;
  protocol?: string;
  region: string;
  inferredRegion: string;
  health: 'unknown' | 'healthy' | 'degraded' | 'unhealthy';
  delayMs: number | null;
  lastCheckedAt: number | null;
  failureCount: number;
  cooldownUntil: number | null;
  excluded: boolean;
  businessSuccesses: number;
  businessFailures: number;
  lastBusiness?: BusinessSample | null;
  lastCompletedAt?: number | null;
  preferBackupUntil?: number | null;
  recheckPending?: boolean;
};

export type NetworkStatus = {
  lastAutomatic?: BusinessSample | null;
  manualCheck?: { completed: number; total: number } | null;
  settings: NetworkSettings;
  kernelRunning: boolean;
  currentNodeId: string | null;
  nodes: NodeView[];
  subscriptionName: string | null;
  subscriptionUpdatedAt: number | null;
  subscriptionKind: 'url' | 'file' | null;
  selectedSubscriptionId: string | null;
  subscriptions: SubscriptionView[];
  pendingUpdate: boolean;
  phase: string;
  error: string | null;
  lastSwitchReason: string | null;
  activeRequests?: number;
  skippedNodes?: number;
  importWarnings?: string[];
};

export type SubscriptionView = {
  error?: string | null;
  requiresUpgrade?: boolean;
  id: string;
  name: string;
  kind: 'url' | 'file';
  nodeCount: number;
  updatedAt: number;
};
