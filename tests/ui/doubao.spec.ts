import { test, expect, type Page } from '@playwright/test';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

async function setup(page: Page) {
  await page.addInitScript(() => {
    const state = { accounts: [] as any[], nativeAccounts:[] as any[],nativeActive:null as string|null,nativePreferred:null as string|null,pendingStart:null as string|null,projects:[] as any[],quotaFailure:false, active: null as string | null, preferred: null as string | null, calls: [] as any[], hold: false, release: null as (() => void) | null, failStop: false, failAddOpen: false };
    let next = 0;
    Object.assign(window, { doubaoFixture: state, __TAURI_INTERNALS__: {
      transformCallback: () => ++next,
      invoke: async (command: string, args: any = {}) => {
        state.calls.push({ command, args });
        switch (command) {
          case 'accounts': case 'logs': case 'usage': case 'api_client_status': return [];
          case 'settings': return { port:18765,concurrency:4,fixedAccount:null,selectionPolicy:'auto' };
          case 'login_status': return {phase:'idle',message:''};
          case 'connection_status': return {mode:'off',configured:false,recoveryPending:false};
          case 'service_status': return {running:false,activeRequests:0,requests:[]};
          case 'scheduling_status': return {policy:'auto',preferredAccountId:null,currentAccountId:null};
          case 'main_visible': return true;
          case 'conversation_usage': return {conversations:[]};
          case 'doubao_pool_status': {const native=args.client==='native';const accounts=native?state.nativeAccounts:state.accounts;const active=native?state.nativeActive:state.active;return {accounts,active,preferred:native?state.nativePreferred:state.preferred,pendingStart:state.pendingStart,projects:state.projects,running:!!active,openedCount:accounts.filter(a=>a.opened).length};}
          case 'doubao_pool_action': {
            if (state.hold) await new Promise<void>(resolve => { state.release = resolve; });
            const native=args.client==='native';const accounts=native?state.nativeAccounts:state.accounts;
            const a=accounts.find(a=>a.id===args.id);
            switch (args.action) {
              case 'add': accounts.push({id:(native?'native-':'web-')+'fixture-'+accounts.length,name:args.name,paused:false,verifiedAt:null,opened:true}); if(state.failAddOpen){accounts[accounts.length-1].opened=false;throw new Error('账号已保存；无法打开独立豆包浏览器。请在账号卡重试');} break;
              case 'verify': a.verifiedAt=Math.floor(Date.now()/1000);a.bindingError=null;if(native&&!state.nativePreferred)state.nativePreferred=a.id; break;
              case 'start': {const chosen=accounts.find(a=>a.id===state.nativePreferred) ?? accounts.find(a=>!a.paused);chosen.opened=true;if(!chosen.verifiedAt||chosen.bindingError){state.pendingStart=chosen.id;throw new Error('尚未确认登录');}state.nativeActive=chosen.id;break;}
              case 'addProject': state.projects.push({id:'project-1',accountId:args.id,name:args.name,directory:args.path});break;
              case 'removeProject': state.projects=state.projects.filter(p=>p.id!==args.id);break;
              case 'use': if(!a.verifiedAt)throw new Error('尚未确认登录，请在官方网页完成登录后重试'); if(native){state.nativeActive=a.id;state.nativePreferred=a.id;}else{state.active=a.id;state.preferred=a.id;}a.opened=true;break;
              case 'refresh': if(state.quotaFailure){a.quotaError='额度查询暂时失败';throw new Error(a.quotaError);}a.quotaError=null;a.quota={updatedAt:Math.floor(Date.now()/1000),remaining:'12.5 万',windows:[{section:'personal',group:'',windowType:1,usedPercent:25,resetAt:null,usedAmount:'250',totalAmount:'1000',unlimited:false,exhausted:false,lessThanOnePercent:false}]};break;
              case 'pause': a.paused=true;break;
              case 'resume': a.paused=false;break;
              case 'remove': if(native)state.nativeAccounts=accounts.filter(item=>item.id!==args.id);else state.accounts=accounts.filter(item=>item.id!==args.id); break;
              case 'stop': if(state.failStop)throw new Error('请先关闭豆包窗口，再重试');if(native)state.nativeActive=null;else state.active=null;accounts.forEach(a=>a.opened=false);break;
            }
            return;
          }
          default:return null;
        }
      },
    } });
  });
  await page.goto('/');
  await page.getByRole('combobox',{name:'工作区',exact:true}).click();
  await page.getByRole('option',{name:'豆包',exact:true}).click();
  await expect(page.getByRole('heading',{name:'还没有豆包账号'})).toBeVisible();
}
async function add(page:Page,name:string){
  await page.getByRole('button',{name:'添加账号',exact:true}).click();
  await page.getByRole('textbox',{name:'账号名称'}).fill(name);
  await page.getByRole('button',{name:'添加并打开'}).click();
  await expect(page.getByRole('heading',{name,exact:true})).toBeVisible();
}

test('official client workspace keeps accounts independent and unknown usage honest',async({page})=>{
  await setup(page);await add(page,'豆包 A');
  await expect(page.getByText('额度未知 · Token 未采集')).toBeVisible();
  await page.getByRole('button',{name:'使用此账号',exact:true}).click();
  await expect(page.getByRole('alert')).toContainText('尚未确认登录');
  await page.getByRole('button',{name:'检查登录',exact:true}).click();
  await page.getByRole('button',{name:'使用此账号',exact:true}).click();
  await expect(page.locator('.doubao-pool-workspace .active-account')).toContainText('豆包 A');
  await add(page,'豆包 B');
  await expect(page.locator('.doubao-pool-workspace .account')).toHaveCount(2);
  await expect(page.locator('.doubao-pool-workspace .active-account')).toHaveCount(1);
  const calls=await page.evaluate(()=>(window as any).doubaoFixture.calls);
  expect(calls.some((c:any)=>['start_pool','claude_pool_start','start_api_connection'].includes(c.command))).toBe(false);
  await page.getByRole('button',{name:'请求日志',exact:true}).click();
  await expect(page.getByText('官方客户端直接连接豆包，请求和 Token 用量未采集。')).toBeVisible();
});

test('pending actions deduplicate clicks and failed stop preserves active account',async({page})=>{
  await setup(page);await add(page,'测试豆包');
  await page.getByRole('button',{name:'检查登录',exact:true}).click();
  await page.getByRole('button',{name:'使用此账号',exact:true}).click();
  await page.evaluate(()=>{const s=(window as any).doubaoFixture;s.hold=true;s.failStop=true;});
  const close=page.getByRole('button',{name:'关闭账号池',exact:true});
  await close.click();
  await expect(page.getByRole('button',{name:'正在处理…',exact:true})).toBeDisabled();
  await page.evaluate(()=>{const s=(window as any).doubaoFixture;s.hold=false;s.release();});
  await expect(page.getByRole('alert')).toContainText('请先关闭豆包窗口');
  await expect(page.locator('.doubao-pool-workspace .active-account')).toContainText('测试豆包');
  expect(await page.evaluate(()=>(window as any).doubaoFixture.calls.filter((c:any)=>c.command==='doubao_pool_action'&&c.args.action==='stop').length)).toBe(1);
});

 test('account cards fit narrow light and dark windows',async({page})=>{
  await setup(page);await add(page,'豆包窗口隔离测试账号');await add(page,'第二个豆包账号');
  const directory=mkdtempSync(join(tmpdir(),'fusion-doubao-ui-'));
  for(const dark of [false,true]){
    await page.evaluate(dark=>{document.documentElement.dataset.theme=dark?'dark':'light';},dark);
    for(const width of [840,1440]){
      await page.setViewportSize({width,height:900});
      expect(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth)).toBe(true);
      await page.screenshot({path:join(directory,`${dark?'dark':'light'}-${width}.png`),fullPage:true});
    }
  }
  console.log('Doubao UI screenshots: '+directory);
});

test('a saved account remains reviewable when opening its browser fails',async({page})=>{
  await setup(page);
  await page.evaluate(()=>{(window as any).doubaoFixture.failAddOpen=true;});
  await page.getByRole('button',{name:'添加账号',exact:true}).click();
  await page.getByRole('textbox',{name:'账号名称'}).fill('浏览器失败保留账号');
  await page.getByRole('button',{name:'添加并打开'}).click();
  await expect(page.getByRole('dialog')).not.toBeVisible();
  await expect(page.getByRole('alert')).toContainText('账号已保存');
  await expect(page.getByRole('heading',{name:'浏览器失败保留账号'})).toBeVisible();
  await expect(page.locator('.doubao-pool-workspace .account')).toHaveCount(1);
});

test('official quota is shown and a failed refresh preserves its previous value',async({page})=>{
 await setup(page);await add(page,'额度测试');await page.getByRole('button',{name:'检查登录',exact:true}).click();
 await page.getByRole('button',{name:'刷新 额度测试 额度',exact:true}).click();
 await expect(page.getByText('可用额度 12.5 万 · Token 未采集')).toBeVisible();
 await expect(page.getByRole('progressbar',{name:'个人 · 5 小时剩余额度'})).toHaveAttribute('aria-valuenow','75');
 await page.evaluate(()=>{(window as any).doubaoFixture.quotaFailure=true;});
 await page.getByRole('button',{name:'刷新 额度测试 额度',exact:true}).click();
 await expect(page.getByText('可用额度 12.5 万 · Token 未采集')).toBeVisible();
 await expect(page.locator('.account').getByText(/上次数据/)).toBeVisible();
});
test('only desktop is exposed and consumption stays visible before official data arrives',async({page})=>{
 await setup(page);
 await expect(page.getByRole('combobox',{name:'豆包使用位置'})).toHaveCount(0);
 await expect(page.getByRole('region',{name:'豆包额度消耗'})).toBeVisible();
 await add(page,'客户端账号');
 await expect(page.getByRole('button',{name:'打开官方客户端',exact:true})).toBeVisible();
 await expect(page.getByRole('button',{name:'启动账号池',exact:true})).toBeEnabled();
 await page.getByRole('button',{name:'检查登录',exact:true}).click();
 await expect(page.getByRole('button',{name:'启动账号池',exact:true})).toBeEnabled();
 await page.getByRole('button',{name:'刷新 客户端账号 额度',exact:true}).click();
 const graph=page.getByRole('region',{name:'豆包额度消耗'});
 await expect(graph.getByRole('progressbar')).toHaveAttribute('aria-valuenow','25');
 await expect(graph.getByText('已用 25%',{exact:true})).toBeVisible();
 const calls=await page.evaluate(()=>(window as any).doubaoFixture.calls.filter((c:any)=>c.command.startsWith('doubao_pool_')));
 expect(calls.every((c:any)=>c.args.client==='native')).toBe(true);
});


test('one click starts backend selection and completes automatically after login',async({page})=>{
 await setup(page);await add(page,'启动重试账号');
 await page.evaluate(()=>{const a=(window as any).doubaoFixture.nativeAccounts[0];a.opened=false;a.bindingError='豆包浏览器未及时响应';});
 await expect(page.getByRole('button',{name:'启动账号池',exact:true})).toBeEnabled();
 await page.getByRole('button',{name:'启动账号池',exact:true}).click();
 const calls=await page.evaluate(()=>(window as any).doubaoFixture.calls);
 expect(calls.some((c:any)=>c.command==='doubao_pool_action'&&c.args.action==='start'&&c.args.id===null)).toBe(true);
 await expect(page.getByRole('heading',{name:'等待豆包登录确认'})).toBeVisible();
 await expect(page.getByText('正在核验 启动重试账号 的登录状态')).toBeVisible();
 await expect(page.getByText('请在 启动重试账号 的官方窗口登录原账号')).toHaveCount(0);
 await page.evaluate(()=>{(window as any).doubaoFixture.nativeAccounts[0].loginRequired=true;});
 await expect(page.getByText('请在 启动重试账号 的官方窗口登录原账号')).toBeVisible();
 await page.evaluate(()=>{const s=(window as any).doubaoFixture;s.nativeAccounts[0].bindingError=null;s.nativeActive=s.pendingStart;s.pendingStart=null;});
 await expect(page.getByRole('heading',{name:'账号池已启动'})).toBeVisible();
 await expect(page.getByRole('alert')).toHaveCount(0);
});

test('local projects retain their original account when the active account changes',async({page})=>{
 await setup(page);await add(page,'项目原账号');
 await page.getByRole('button',{name:'检查登录',exact:true}).click();
 await page.getByRole('button',{name:'添加本机项目',exact:true}).click();
 const dialog=page.getByRole('dialog',{name:'添加豆包本机项目'});
 await dialog.getByLabel('项目名称').fill('项目 A');
 await dialog.getByLabel('本机目录').fill('C:/fixture/project');
 await dialog.getByRole('button',{name:'保存项目'}).click();
 await add(page,'项目备用账号');
 await page.evaluate(()=>{const s=(window as any).doubaoFixture;s.nativeActive=s.nativeAccounts[1].id;});
 const projects=page.getByRole('region',{name:'豆包本机项目'});
 await expect(projects).toContainText('项目原账号');
 await expect(projects).toContainText('C:/fixture/project');
 await projects.getByRole('button',{name:'查看原账号项目'}).click();
 expect(await page.evaluate(()=>(window as any).doubaoFixture.calls.some((c:any)=>c.args.action==='openProjectOwner'&&c.args.id==='project-1'))).toBe(true);
 await page.getByRole('button',{name:'查看豆包项目'}).first().click();
 expect(await page.evaluate(()=>(window as any).doubaoFixture.calls.some((c:any)=>c.args.action==='openOfficialProjects'&&c.args.id==='native-fixture-0'))).toBe(true);
});
