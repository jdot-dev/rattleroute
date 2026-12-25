'use strict';
(() => {
const $=id=>document.getElementById(id);
const el=(tag,text,cls)=>{const node=document.createElement(tag);if(text!==undefined&&text!==null)node.textContent=String(text);if(cls)node.className=cls;return node};
const mount=(p,...children)=>{p.append(...children);return p};
const num=n=>Number.isSafeInteger(n)&&n>=0?n:null;
const fmt=n=>num(n)===null?'—':n.toLocaleString('en-US');
const sum=(rows,field)=>{let total=0;for(const row of rows){if(num(row[field])===null||!Number.isSafeInteger(total+row[field]))return null;total+=row[field]}return total};
const txt=v=>typeof v==='string'&&v.length?v:'—';
const stamp=n=>num(n)===null||!Number.isFinite(new Date(n*1000).getTime())?'—':new Date(n*1000).toLocaleString();
const badge=(text,tone='neutral')=>el('span',text,'tag '+tone);
const code=v=>el('code',txt(v)), small=v=>el('span',v,'cell-sub');
const stateBadge=row=>row.pending!=null?badge(row.pending_state==='review'?'Review required':row.pending_state==='busy'?'In flight':'Pending · unknown','warn'):row.blocked?badge(row.blocked.replaceAll('_',' '),'warn'):badge('Eligible','good');
const selectedLabel=r=>r.selected?txt(r.selected.account)+' · '+txt(r.selected.model):'No eligible target';
const meta={overview:['CONTROL PLANE','Overview','Inspect the listener before dispatching work.'],accounts:['CONNECTIONS','Providers & accounts','Shared accounts are counted once.'],models:['CATALOG','Models','Eligible aliases and configured targets.'],routes:['COMBOS & ROUTING','Route inspection','Configured targets, requirements and block reasons.'],review:['LEDGER & HEALTH','Usage & review','Local reservations, reported usage and pending attempts.']};
let editor=null;
function disposeEditor(){editor?.destroy();editor=null}
let secret='',view='overview',snapshot=null,catalog=null,query='',routeId=null,generation=0,controller=null,previewController=null,timer=null,inFlight=false;
const trustedOrigin=location.protocol==='http:'&&location.hostname==='127.0.0.1';
const match=(...items)=>items.some(v=>String(v??'').toLowerCase().includes(query));
async function api(path,signal,body=null){
 if(!['/v1/routes','/v1/models','/v1/routes/explain','/v1/routes/config','/v1/routes/config/preview'].includes(path)||!trustedOrigin||!secret)throw new Error('locked');
 const result=await fetch(path,{method:body===null?'GET':path==='/v1/routes/config/preview'?'PATCH':'POST',headers:{Authorization:'Bearer '+secret,...(body===null?{}:{'Content-Type':'application/json'})},...(body===null?{}:{body:JSON.stringify(body)}),credentials:'omit',redirect:'error',mode:'same-origin',cache:'no-store',referrerPolicy:'no-referrer',signal});
 if(!result.ok){const e=new Error('listener');e.status=result.status;throw e}
 if(!(result.headers.get('content-type')||'').includes('application/json'))throw new Error('invalid');
 return await result.json();
}
const validRow=r=>r&&typeof r.account==='string'&&typeof r.model==='string'&&(r.blocked===null||typeof r.blocked==='string');
const validRoute=r=>r&&typeof r.id==='string'&&Array.isArray(r.candidates)&&r.candidates.every(validRow)&&(r.selected===null||(r.selected&&typeof r.selected.account==='string'&&typeof r.selected.model==='string'));
function validate(s,m){if(!s||s.source!=='live'||num(s.sequence)===null||!Array.isArray(s.routes)||!s.routes.every(validRoute)||!m||!Array.isArray(m.data)||!m.data.every(r=>r&&typeof r.id==='string'))throw new Error('invalid')}
function accounts(){
 const rows=new Map();
 for(const route of snapshot.routes)for(const a of route.candidates){
  if(!rows.has(a.account))rows.set(a.account,{...a,aliases:[],eligible:[]});
  const x=rows.get(a.account);if(!x.aliases.includes(route.id))x.aliases.push(route.id);
  if(!a.blocked&&!x.eligible.includes(route.id))x.eligible.push(route.id);
 }return [...rows.values()].sort((a,b)=>a.account.localeCompare(b.account))
}
const models=()=>[...new Set(catalog.data.map(x=>x.id))].sort();
function status(text,tone=''){$('session-status').textContent=text;$('status-dot').className='dot'+(tone?' '+tone:'')}
function error(text=''){$('auth-error').textContent=text;$('auth-error').hidden=!text}
function lock(message=''){
 disposeEditor();generation++;controller?.abort();previewController?.abort();controller=null;previewController=null;inFlight=false;secret='';snapshot=null;catalog=null;query='';routeId=null;
 $('client-key').value='';$('search').value='';$('content').replaceChildren();$('data-panel').hidden=true;$('auth-panel').hidden=false;$('refresh').disabled=true;$('lock').disabled=true;
 $('freshness').textContent='No snapshot';$('freshness').className='tag neutral';for(const id of ['snapshot-source','snapshot-sequence','snapshot-updated'])$(id).textContent='';
 $('auto-refresh').checked=false;if(timer!==null)clearInterval(timer);timer=null;status(message?'Disconnected':'Locked',message?'warning':'');error(message);
}
async function refresh(){
 if(!secret||inFlight)return;
 disposeEditor();
 const started=generation;inFlight=true;const ctrl=new AbortController();controller=ctrl;
 $('refresh').disabled=true;status('Reading local listener…','warning');const timeout=setTimeout(()=>ctrl.abort(),8000);
 try{
  const [data,m]=await Promise.all([api('/v1/routes',ctrl.signal),api('/v1/models',ctrl.signal)]);
  if(started!==generation)return;validate(data,m);snapshot=data;catalog=m;
  if(!snapshot.routes.some(r=>r.id===routeId))routeId=snapshot.routes[0]?.id??null;
  $('auth-panel').hidden=true;$('data-panel').hidden=false;$('lock').disabled=false;$('freshness').textContent='Live snapshot';$('freshness').className='tag good';
  $('snapshot-source').textContent='Source: '+snapshot.source;$('snapshot-sequence').textContent='Ledger sequence: '+fmt(snapshot.sequence);$('snapshot-updated').textContent='Observed: '+stamp(snapshot.observed_at);
  status('Connected · read only','live');error();render()
 }catch(e){if(started!==generation)return;lock(e.status===401?'The listener refused this key. Check RR_CLIENT_KEY and try again.':e.status===429?'Router busy. Reconnect when available.':'Could not verify a fresh snapshot. Check the named-route listener and reconnect.')}
 finally{clearTimeout(timeout);if(started===generation){inFlight=false;controller=null;$('refresh').disabled=!secret}}
}
function section(title,desc,children,cls='section'){
 return mount(el('section',null,'panel '+cls),mount(el('div',null,'section-head'),mount(el('div'),el('h2',title),el('p',desc))),...children)
}
function metric(label,value,detail,alert=false){return mount(el('article',null,'panel metric'+(alert?' alert':'')),el('div',label,'label'),el('div',value,'value'),el('div',detail,'detail'))}
function table(headers,rows,cls=''){
 if(!rows.length)return el('div','No matching records in this snapshot.','empty');
 const t=el('table',null,cls),h=el('thead'),b=el('tbody'),tr=el('tr');
 for(const header of headers){const cell=el('th',header);cell.scope='col';tr.append(cell)}h.append(tr);
 for(const row of rows){const r=el('tr');for(const value of row){const cell=el('td');if(value instanceof Node)cell.append(value);else cell.textContent=String(value??'—');r.append(cell)}b.append(r)}
 return mount(el('div',null,'table-wrap'),mount(t,h,b))
}
const note=text=>el('p',text,'note');
function link(route){const btn=el('button',route.id,'route-select');btn.type='button';btn.addEventListener('click',()=>{routeId=route.id;selectView('routes')});return btn}
function pendingRows(rows){
 const p=rows.filter(a=>a.pending!=null);if(!p.length)return el('div','No pending attempts in this live snapshot.','empty');
 return mount(el('div'),...p.map(a=>mount(el('div',null,'review-row'),mount(el('div'),code(a.account),el('p','Attempt '+fmt(a.pending)+' · '+(a.pending_state==='review'?'Review the ledger before retrying.':a.pending_state==='busy'?'Request is in flight. Do not acknowledge while running.':'Cannot confirm active attempt; review ledger.'))),stateBadge(a))))
}
function overview(){
 const a=accounts(),p=a.filter(x=>x.pending!=null);
 const tiles=mount(el('div',null,'metrics'),metric('Configured routes',fmt(snapshot.routes.length),'Operator-defined aliases'),metric('Available aliases',fmt(models().length),'/v1/models · separate GET'),metric('Observed accounts',fmt(a.length),'Distinct accounts in routes'),metric('Pending accounts',fmt(p.length),'In flight / needs review',p.length>0));
 const rows=snapshot.routes.map(r=>[link(r),badge(txt(r.access)),txt(r.strategy),selectedLabel(r),r.selected?badge('Eligible','good'):badge('Blocked','warn')]);
 return [tiles,section('Routing overview','Default request requirements; not a prediction for a particular prompt.',[table(['Alias','Access','Strategy','Selected target','State'],rows)]),
 mount(el('div',null,'split'),section('Pending review','From the live local ledger.',[pendingRows(a)]),section('Usage signals','Cumulative reported usage; de-duplicated by account.',[table(['Ledger sequence','Completions','Input tokens','Output tokens'],[[fmt(snapshot.sequence),fmt(sum(a,'completed')),fmt(sum(a,'prompt_tokens')),fmt(sum(a,'completion_tokens'))]],'tight'),note('Local reservations are not provider charges. Usage can be absent; reports count only completed calls with usage.')]))]
}
function accountsView(){
 const rows=accounts().filter(a=>match(a.account,a.provider,a.api,...a.aliases)).map(a=>[mount(el('div'),code(a.account),small(txt(a.provider)+' / '+txt(a.api))),mount(el('div'),el('span',a.eligible.length+' / '+a.aliases.length+' routes'),small(a.aliases.join(', '))),fmt(a.daily_left),fmt(a.minute_left),fmt(a.cooldown_seconds),a.pending==null?badge('None'):stateBadge(a),txt(a.last_outcome)]);
 return [section('Account inventory','Provider APIs, shared quotas and latest durable outcomes.',[table(['Account / provider','Eligible routes','Daily left','Minute left','Cooldown (s)','Pending','Last outcome'],rows),note('Only accounts referenced by routes are visible. Credentials, billing quota sync and account editing are not exposed. Eligibility is route-specific.')])]
}
function modelsView(){
 const aliases=models().filter(id=>match(id));const rows=[];
 for(const route of snapshot.routes)for(const a of route.candidates)if(match(route.id,a.model,a.account,a.expected_model))rows.push([link(route),code(a.model),txt(a.expected_model),code(a.account),fmt(a.max_tokens),fmt(a.max_input_bytes),a.stream===true?'Yes':a.stream===false?'No':'—',a.tools===true?'Yes':a.tools===false?'No':'—',stateBadge(a)]);
 return [section('Available aliases','From the authenticated /v1/models endpoint.',[table(['Public alias','Catalog state'],aliases.map(id=>[code(id),badge('Listed','good')]))]),
 section('Configured model targets','Includes unavailable targets; no provider catalog request.',[table(['Route','Requested model','Expected model','Account','Max output','Max input bytes','Stream','Tools','State'],rows),note('The alias catalog and routing status are separate local reads; this is not the full provider catalog. Limits are operator-configured.')])]
}
function candidateTable(route){
 return table(['Account / adapter','Model','Priority','Quota left (day / min)','Max output','Stream / tools','Eligibility'],route.candidates.map((a,i)=>[mount(el('div'),code(a.account),small(txt(a.api)+' · position '+(i+1))),mount(el('div'),code(a.model),small(a.expected_model?'Expected: '+a.expected_model:'')),fmt(a.priority),fmt(a.daily_left)+' / '+fmt(a.minute_left),fmt(a.max_tokens),(a.stream===true?'Stream':a.stream===false?'No stream':'—')+' / '+(a.tools===true?'Tools':a.tools===false?'No tools':'—'),stateBadge(a)]))
}
function reviewView(){
 const all=accounts(),a=all.filter(x=>match(x.account,x.provider,x.last_outcome,x.pending_state,...x.aliases));const tokenTotal=[sum(all,'prompt_tokens'),sum(all,'completion_tokens')];
 return [mount(el('div',null,'metrics'),metric('Ledger sequence',fmt(snapshot.sequence),'Durable reservations · all accounts'),metric('Completions',fmt(sum(all,'completed')),'Observed accounts · cumulative'),metric('Usage reports',fmt(sum(all,'usage_reports')),'Completed calls reporting usage'),metric('Reported tokens',fmt(tokenTotal.every(n=>n!==null)?tokenTotal[0]+tokenTotal[1]:null),'Input + output; not cost')),
 section('Pending attempt review','Current account state; no replay or refund here.',[pendingRows(a)]),
 section('Latest account outcomes','Not a request log or time series.',[table(['Account','Last outcome','Pending','Completions','Usage reports','Prompt tokens','Completion tokens','Latency (ms)'],a.map(x=>[code(x.account),txt(x.last_outcome),x.pending==null?'—':fmt(x.pending),fmt(x.completed),fmt(x.usage_reports),fmt(x.prompt_tokens),fmt(x.completion_tokens),fmt(x.latency_ms)])),note('A refused attempt may consume a local debit. Detailed per-request refusal diagnostics go to the calling API/CLI/MCP; this page shows only the last persisted outcome and pending state. No cost estimate is available.')])]
}
function previewPanel(route){
 const form=el('form'),output=el('div','Preview sends requirements only; no prompt.','note');output.setAttribute('role','status');
 const controls=el('div',null,'preview-controls');
 function field(label,type,value,min,max){const input=el('input');input.type=type;input.value=value;if(min!==undefined)input.min=String(min);if(max!==undefined)input.max=String(max);if(type==='number')input.required=true;controls.append(mount(el('label'),el('span',label),input));return input}
 const tokens=field('Output tokens','number','384',1,65536),bytes=field('Input bytes','number','1024',1,131072),stream=field('Streaming','checkbox',''),tools=field('Tools','checkbox','');
 const button=el('button','Preview eligibility','secondary');button.type='submit';controls.append(button);form.append(controls);
 form.addEventListener('submit',async e=>{
  e.preventDefault();if(!snapshot||!secret||!form.reportValidity())return;previewController?.abort();const ctrl=new AbortController();previewController=ctrl;
  const started=generation;button.disabled=true;output.textContent='Reading routing decision…';const timeout=setTimeout(()=>ctrl.abort(),8000);
  try{
   const plan=await api('/v1/routes/explain',ctrl.signal,{model:route.id,max_tokens:Number(tokens.value),input_bytes:Number(bytes.value),stream:stream.checked,tools:tools.checked});
   if(started!==generation||!form.isConnected||ctrl.signal.aborted)return;if(!validRoute(plan)||plan.id!==route.id)throw new Error('invalid');
   output.replaceChildren(el('p',plan.selected?'Would select '+selectedLabel(plan):'No eligible target for these requirements.'),candidateTable(plan));
  }catch(err){if(started!==generation||!form.isConnected)return;output.textContent=err.status===404?'The metadata-only explain endpoint is not installed on this listener. Use rr routes explain FILE ID in the terminal.':err.status===401?'Key refused. Refresh or reconnect.':'Could not verify preview. No routing result is assumed.'}
  finally{clearTimeout(timeout);if(previewController===ctrl)previewController=null;button.disabled=false}
 });return section('Preview request requirements','Requirements only. Never dispatches a prompt.',[form,output])
}
function routesView(){
 const visible=snapshot.routes.filter(r=>match(r.id,r.access,r.strategy,...r.candidates.flatMap(a=>[a.model,a.account,a.provider])));
 if(!visible.length)return [el('div','No routes match this filter.','empty')];
 const route=visible.find(r=>r.id===routeId)||visible[0];routeId=route.id;const grid=el('div',null,'route-grid');
 for(const r of visible){const b=el('button',null,'route-card'+(r.id===routeId?' active':''));b.type='button';b.setAttribute('aria-pressed',String(r.id===routeId));b.append(mount(el('div',null,'route-header'),el('strong',r.id),r.selected?badge('Eligible','good'):badge('Blocked','warn')),el('small',txt(r.access)+' · '+txt(r.strategy)+' · '+fmt(r.max_attempts)+' attempt(s)'),el('small',selectedLabel(r)));b.addEventListener('click',()=>{routeId=r.id;render()});grid.append(b)}
 editor=window.RRRouteEditor.create({routeId:route.id,request:api,onUnauthorized:()=>lock('Route draft key refused. Connect again.')});
 return [grid,section(route.id+' · target order','Default requirements, sorted by the listener; state can change.',[candidateTable(route),note('Configuration changes are drafts only. Switching routes, filtering, manual refresh or locking discards the unsaved draft.')]),editor.root,previewPanel(route)]
}
function render(){disposeEditor();if(!snapshot)return;$('view-controls').hidden=view==='overview';$('content').replaceChildren(...({overview,accounts:accountsView,models:modelsView,routes:routesView,review:reviewView}[view]()))}
function selectView(next){
 previewController?.abort();view=next;query='';$('search').value='';
 const [eyebrow,title,desc]=meta[view];$('page-eyebrow').textContent=eyebrow;$('page-title').textContent=title;$('page-description').textContent=desc;
 document.querySelectorAll('[data-view]').forEach(b=>{const active=b.dataset.view===view;b.classList.toggle('current',active);if(active)b.setAttribute('aria-current','page');else b.removeAttribute('aria-current')});render()
}
document.querySelectorAll('[data-view]').forEach(b=>b.addEventListener('click',()=>selectView(b.dataset.view)));
$('connect-form').addEventListener('submit',event=>{
 event.preventDefault();const key=$('client-key').value;$('client-key').value='';
 if(!trustedOrigin){error('Open http://127.0.0.1:<listener-port>/dashboard. Credentials never leave this origin.');return}
 if(!key||key.length>512||/[^!-~]/.test(key)){error('Enter the listener key without whitespace.');return}
 if(inFlight)return;generation++;secret=key;error();$('lock').disabled=false;refresh()
});
$('refresh').addEventListener('click',refresh);$('lock').addEventListener('click',()=>lock());
$('search').addEventListener('input',event=>{query=event.target.value.trim().toLowerCase();render()});
$('auto-refresh').addEventListener('change',()=>{if(timer!==null)clearInterval(timer);timer=null;if($('auto-refresh').checked)timer=setInterval(()=>{if(!document.hidden&&!editor?.isOpen())refresh()},15000)});
window.addEventListener('pagehide',()=>lock());
if(!trustedOrigin)error('Use the listener’s 127.0.0.1 address for this dashboard.');
})();
