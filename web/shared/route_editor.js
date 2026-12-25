'use strict';
// Shared route draft controller; no apply endpoint, secrets, or storage.
(() => {
  const el = (tag, text, cls) => {
    const n = document.createElement(tag);
    if (text !== undefined && text !== null) n.textContent = String(text);
    if (cls) n.className = cls;
    return n;
  };
  const add = (p, ...items) => { p.append(...items); return p };
  const button = (text, fn) => {
    const b = el('button', text); b.type = 'button'; b.addEventListener('click', fn); return b;
  };
  const priority = n => Number.isSafeInteger(n) && n >= 0 && n <= 65535;
  const pair = t => JSON.stringify([t.account, t.model]);
  const target = t => t && typeof t.account === 'string' && t.account && typeof t.model === 'string' && t.model && priority(t.priority);
  const route = r => r && typeof r.id === 'string' && typeof r.access === 'string' && typeof r.strategy === 'string' &&
    priority(r.max_attempts) && Array.isArray(r.targets) && r.targets.length > 0 &&
    r.targets.every(target) && new Set(r.targets.map(pair)).size === r.targets.length;
  const projection = r => ({id:r.id,access:r.access,strategy:r.strategy,max_attempts:r.max_attempts,targets:r.targets.map(t=>({account:t.account,model:t.model,priority:t.priority}))});
  const equal = (a,b) => route(a) && route(b) && JSON.stringify(projection(a)) === JSON.stringify(projection(b));
  const revision = r => typeof r === 'string' && /^[0-9a-f]{64}$/.test(r);
  function readConfig(value,id) {
    if (!value || !revision(value.revision) || !Array.isArray(value.strategies) ||
        !value.strategies.length || !value.strategies.every(s=>typeof s==='string'&&s.length>0) ||
        new Set(value.strategies).size!==value.strategies.length || !Array.isArray(value.routes) || !value.routes.every(route)) throw new Error('invalid-config');
    const matches=value.routes.filter(r=>r.id===id);
    if(matches.length!==1||!value.strategies.includes(matches[0].strategy))throw new Error('unknown-route');
    return {revision:value.revision,strategies:[...value.strategies],route:projection(matches[0])};
  }
  function requestDraft(base,draft){
    if(!base||!route(draft)||draft.id!==base.route.id||draft.access!==base.route.access||draft.max_attempts!==base.route.max_attempts||
      !base.strategies.includes(draft.strategy)||draft.targets.length!==base.route.targets.length||
      draft.targets.some(t=>!base.route.targets.some(old=>pair(old)===pair(t))))throw new Error('invalid-draft');
    return {revision:base.revision,route:{id:draft.id,strategy:draft.strategy,targets:draft.targets.map(t=>({account:t.account,model:t.model,priority:t.priority}))}};
  }
  function validatePreview(value,base,draft) {
    if(!value||value.revision!==base.revision||value.valid!==true||value.applied!==false||
       typeof value.changed!=='boolean'||!equal(value.before,base.route)||!equal(value.after,draft)||
       value.changed===equal(base.route,draft)||!value.selection||value.selection.id!==draft.id||value.selection.source!=='live'||
       !Array.isArray(value.selection.candidates)||!(value.selection.selected===null||
         (value.selection.selected&&typeof value.selection.selected.account==='string'&&typeof value.selection.selected.model==='string')))throw new Error('invalid-preview');
    return value;
  }
  function create({routeId,request,onUnauthorized=()=>{}}){
    const root=el('section',null,'rr-editor');
    root.setAttribute('aria-label','Route draft editor');
    let base=null,draft=null,ctrl=null,version=0,stale=false,disposed=false,opened=false;
    const heading=el('h3','Route draft & preview');
    const help=el('p','Edit only strategy, existing target order and priority. Server validation is read-only; no save or apply exists here. Switching views, filtering, refreshing, or locking discards this draft.','rr-help');
    const load=button('Edit route draft',loadConfig),close=button('Discard draft',()=>reset(true));
    const actions=add(el('div',null,'rr-actions'),load,close);close.hidden=true;
    const status=el('p',null,'rr-status');status.setAttribute('role','status');status.setAttribute('aria-live','polite');
    const body=el('div',null,'rr-editor-body');body.hidden=true;
    root.append(heading,help,actions,status,body);
    const stop=()=>{version++;ctrl?.abort();ctrl=null};
    function message(text,state=''){status.textContent=text;status.dataset.state=state}
    function reset(showMessage=false){
      stop();base=null;draft=null;stale=false;opened=false;body.replaceChildren();body.hidden=true;close.hidden=true;load.disabled=false;load.textContent='Edit route draft';
      message(showMessage?'Draft discarded. No changes were applied.':'');
    }
    function destroy(){disposed=true;reset();root.remove()}
    async function call(path,payload=null){
      stop();const current=version;const controller=new AbortController();ctrl=controller;
      const timeout=setTimeout(()=>controller.abort(),8000);
      try{
        const value=await request(path,controller.signal,payload);
        if(disposed||current!==version||controller.signal.aborted)throw new Error('aborted');
        return value;
      }finally{clearTimeout(timeout);if(ctrl===controller)ctrl=null}
    }
    async function loadConfig(){
      if(disposed)return;
      reset();opened=true;close.hidden=false;load.disabled=true;message('Reading sanitized route configuration…');
      const current=version+1;
      try{
        const value=await call('/v1/routes/config');if(disposed||version!==current)return;
        base=readConfig(value,routeId);draft=projection(base.route);load.textContent='Reload config · discard draft';load.disabled=false;
        render('Configuration loaded. No validation or mutation has occurred.');
      }catch(e){
        if(disposed||version!==current)return;
        if(e.status===401){reset();onUnauthorized();return}
        reset();message(e.status===404||e.status===405?'Route-draft API unavailable on this listener.':'Could not read a valid redacted route revision. No draft was created.','warn');
      }
    }
    const blockedReasons=new Set(['output_limit','input_limit','stream_unsupported','tools_unsupported','temperature_unsupported','unpriced_disabled','busy','review','pending_unknown','missing_key','lease_closed','cooldown','daily_limit','minute_limit']);
    function render(text=''){
      if(!base||!draft||disposed)return;
      body.hidden=false;body.replaceChildren();
      const info=add(el('div',null,'rr-revision'),el('strong','Base revision'),el('code',base.revision),el('span','Route: '+draft.id+' · access '+draft.access+' · max attempts '+draft.max_attempts));
      body.append(info);
      const strategy=el('select');strategy.setAttribute('aria-label','Routing strategy');
      for(const name of base.strategies){const option=el('option',name);option.value=name;strategy.append(option)}
      strategy.value=draft.strategy;
      body.append(add(el('label',null,'rr-field'),el('span','Routing strategy'),strategy));
      const list=el('ol',null,'rr-targets');
      const diffHeading=el('h4','Draft diff · unvalidated'),diff=el('ul',null,'rr-changes'),out=el('div',null,'rr-preview');out.hidden=true;
      const preview=button('Validate & preview',submit);
      function changes(){
        const items=[];
        if(base.route.strategy!==draft.strategy)items.push('Strategy: '+base.route.strategy+' → '+draft.strategy);
        draft.targets.forEach((t,i)=>{
          const oldIndex=base.route.targets.findIndex(old=>pair(old)===pair(t));const old=base.route.targets[oldIndex];
          if(oldIndex!==i)items.push(t.account+' / '+t.model+': position '+(oldIndex+1)+' → '+(i+1));
          if(!priority(t.priority))items.push(t.account+' / '+t.model+': invalid priority');
          else if(old.priority!==t.priority)items.push(t.account+' / '+t.model+': priority '+old.priority+' → '+t.priority);
        });
        diff.replaceChildren(...(items.length?items:['No draft changes.']).map(item=>el('li',item)));
        preview.disabled=stale||!draft.targets.every(t=>priority(t.priority));
      }
      function edited(){
        stop();out.replaceChildren();out.hidden=true;diffHeading.textContent='Draft diff · unvalidated';changes();
        message(stale?'Revision is stale. Reload configuration to start a fresh draft.':'Draft changed. Server validation required.','warn');
      }
      strategy.addEventListener('change',()=>{draft.strategy=strategy.value;edited()});
      draft.targets.forEach((t,i)=>{
        const row=el('li',null,'rr-target');
        const identity=add(el('div',null,'rr-identity'),el('strong',t.account),el('span',t.model));
        const input=el('input');input.type='number';input.min='0';input.max='65535';input.step='1';input.required=true;input.value=priority(t.priority)?String(t.priority):'';input.setAttribute('aria-label','Priority for '+t.account+' / '+t.model);
        input.addEventListener('input',()=>{t.priority=input.value===''?NaN:input.valueAsNumber;edited()});
        const up=button('↑ Move up',()=>move(i,i-1)),down=button('↓ Move down',()=>move(i,i+1));
        up.setAttribute('aria-label','Move up '+t.account+' / '+t.model);down.setAttribute('aria-label','Move down '+t.account+' / '+t.model);
        up.disabled=i===0;down.disabled=i===draft.targets.length-1;
        row.append(identity,add(el('label',null,'rr-field rr-priority'),el('span','Priority'),input),add(el('div',null,'rr-move'),up,down));list.append(row);
      });
      function move(from,to){
        if(to<0||to>=draft.targets.length)return;
        const [item]=draft.targets.splice(from,1);draft.targets.splice(to,0,item);stop();render('Draft changed. Server validation required.');
      }
      body.append(el('h4','Configured target order'),el('p','Reordering keeps each target’s priority. Lower priorities may win regardless of position; the server chooses.','rr-help'),list,
        diffHeading,diff,preview,out);
      changes();message(text,stale?'warn':'');
      async function submit(){
        if(stale||disposed)return;
        let payload;try{payload=requestDraft(base,draft)}catch{message('Invalid draft. Priorities must be whole numbers from 0 through 65535.','warn');changes();return}
        const proposed=projection(draft);preview.disabled=true;out.hidden=true;out.replaceChildren();diffHeading.textContent='Draft diff · unvalidated';message('Checking draft against the current server revision…');
        const current=version+1;
        try{
          const response=await call('/v1/routes/config/preview',payload);if(disposed||version!==current)return;
          const result=validatePreview(response,base,proposed),selection=result.selection;
          const validSelection=t=>t&&typeof t.account==='string'&&typeof t.model==='string'&&proposed.targets.some(x=>pair(x)===pair(t));
          const validCandidate=t=>validSelection(t)&&proposed.targets.some(x=>pair(x)===pair(t)&&x.priority===t.priority)&&(t.blocked===null||typeof t.blocked==='string');
          if(selection.candidates.length!==proposed.targets.length||selection.candidates.some(t=>!validCandidate(t))||new Set(selection.candidates.map(pair)).size!==proposed.targets.length||(selection.selected!==null&&(!validSelection(selection.selected)||!selection.candidates.some(c=>pair(c)===pair(selection.selected)&&c.blocked===null))))throw new Error('invalid-selection');
          const firstEligible=selection.candidates.find(c=>c.blocked===null);
          if(firstEligible?selection.selected===null||pair(firstEligible)!==pair(selection.selected):selection.selected!==null)throw new Error('inconsistent-selection');
          out.hidden=false;out.append(el('h4','Server validation · preview only'),
            el('p',result.changed?'Draft differs from the base revision. Nothing applied.':'Draft matches the base revision. Nothing applied.'),
            el('p','Base revision: '+result.revision,'rr-revision-text'),
            el('p',selection.selected?'Would select '+selection.selected.account+' / '+selection.selected.model:'No eligible target for default request requirements.'),
            el('h4','Server candidate order'));
          const candidates=el('ol');for(const c of selection.candidates)candidates.append(el('li',c.account+' / '+c.model+' · '+(c.blocked===null?'eligible':blockedReasons.has(c.blocked)?c.blocked.replaceAll('_',' '):'restricted (reason not shown)')));
          out.append(candidates,el('p','Default output requirement; no streaming/tools, input size unspecified. The preview never sends a prompt, updates config or debits the ledger.','rr-help'));
          diffHeading.textContent='Draft diff · server-validated';message('Server validated this exact draft. Not applied.','ok');
        }catch(e){
          if(disposed||version!==current)return;
          if(e.status===401){reset();onUnauthorized();return}
          if(e.status===409){stale=true;message('Stale revision. Reload config to discard this draft and obtain the current revision.','warn')}
          else if(e.status===400)message('Server rejected the draft. Check strategy, target order and priority. Nothing applied.','warn');
          else if(e.status===404||e.status===405){stale=true;message('Route-draft preview API unavailable on this listener. Nothing applied.','warn')}
          else message('Could not verify the server preview. Do not treat this draft as validated.','warn');
        }finally{if(!disposed&&version===current)changes()}
      }
    }
    return {root,destroy,isOpen:()=>opened};
  }
  // Expose the UI factory only; no access to credentials or persistent state.
  window.RRRouteEditor=Object.freeze({create});
})();
