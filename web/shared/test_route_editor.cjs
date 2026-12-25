'use strict';
// Lightweight DOM-contract tests for the actual shared editor; no browser, network, or build.
const test=require('node:test'), assert=require('node:assert/strict');
class Node {
  constructor(tag){this.tagName=tag;this.children=[];this.attrs={};this.listeners={};this.dataset={};this.hidden=false;this.disabled=false;this.value='';this._text='';this.parent=null}
  get textContent(){return this._text+this.children.map(n=>n.textContent).join('')}
  set textContent(v){this._text=String(v);this.children=[]}
  get valueAsNumber(){return this.value===''?NaN:Number(this.value)}
  append(...nodes){for(const n of nodes){n.parent=this;this.children.push(n)}}
  replaceChildren(...nodes){this._text='';this.children=[];this.append(...nodes)}
  setAttribute(k,v){this.attrs[k]=String(v)}
  addEventListener(k,cb){this.listeners[k]=cb}
  remove(){if(this.parent)this.parent.children=this.parent.children.filter(n=>n!==this);this.parent=null}
  async event(kind){if(kind==='click'&&this.disabled)return;return this.listeners[kind]?.({target:this})}
}
global.document={createElement:tag=>new Node(tag)};global.window={};
require('./route_editor.js');
const rev='a'.repeat(64),fresh='b'.repeat(64);
const original={id:'demo',access:'local',strategy:'balanced',max_attempts:2,targets:[
 {account:'alpha',model:'model-a',priority:2},{account:'beta',model:'model-b',priority:5}]};
const clone=v=>JSON.parse(JSON.stringify(v));
const config=(r=rev)=>({revision:r,strategies:['balanced','priority','latency','round-robin'],routes:[clone(original)]});
const response=(body,props={})=>{
 const after={...clone(original),strategy:body.route.strategy,targets:clone(body.route.targets)};
 return {revision:body.revision,valid:true,applied:false,changed:JSON.stringify(after)!==JSON.stringify(original),before:clone(original),after,
   selection:{id:'demo',source:'live',selected:{account:after.targets[0].account,model:after.targets[0].model},candidates:after.targets.map(t=>({...t,blocked:null}))},...props};
};
function all(root,fn){return [...(fn(root)?[root]:[]),...root.children.flatMap(n=>all(n,fn))]}
function find(root,fn){const row=all(root,fn)[0];assert.ok(row,'control must exist');return row}
const btn=(editor,text)=>find(editor.root,n=>n.tagName==='button'&&n.textContent===text);
const field=(editor,label)=>find(editor.root,n=>n.attrs['aria-label']===label);
const editor=handler=>window.RRRouteEditor.create({routeId:'demo',request:handler});
const fail=status=>Object.assign(new Error('fixture'),{status});

test('complete route permutation, offered round-robin, priority diff, typed server result, no mutation',async()=>{
 let calls=[],e=editor(async(path,signal,body)=>{calls.push([path,body]);return body?response(body):config()});
 await btn(e,'Edit route draft').event('click');
 assert.equal(e.isOpen(),true);assert.match(e.root.textContent,/Base revision/);assert.match(e.root.textContent,new RegExp(rev));
 const select=field(e,'Routing strategy');assert.deepEqual(select.children.map(x=>x.value),['balanced','priority','latency','round-robin']);
 select.value='round-robin';await select.event('change');
 await field(e,'Move up beta / model-b').event('click');
 const input=field(e,'Priority for beta / model-b');input.value='0';await input.event('input');
 assert.match(e.root.textContent,/Strategy: balanced → round-robin/);
 assert.match(e.root.textContent,/beta \/ model-b: position 2 → 1/);
 assert.match(e.root.textContent,/beta \/ model-b: priority 5 → 0/);
 await btn(e,'Validate & preview').event('click');
 assert.deepEqual(calls,[['/v1/routes/config',null],['/v1/routes/config/preview',{revision:rev,route:{id:'demo',strategy:'round-robin',targets:[{account:'beta',model:'model-b',priority:0},{account:'alpha',model:'model-a',priority:2}]}}]]);
 assert.match(e.root.textContent,/Server validated this exact draft. Not applied/);
 assert.match(e.root.textContent,/Would select beta \/ model-b/);
 assert.match(e.root.textContent,/Draft diff · server-validated/);
 assert.equal(all(e.root,n=>n.tagName==='button'&&/^(apply|save)$/i.test(n.textContent)).length,0);
 await btn(e,'Discard draft').event('click');assert.equal(e.isOpen(),false);assert.doesNotMatch(e.root.textContent,/server-validated|model-b/);assert.equal(calls.length,2);
});
test('invalid priorities never request preview and a stale revision requires explicit reload',async()=>{
 let calls=[],current=rev,stale=true,e=editor(async(path,signal,body)=>{calls.push([path,body]);if(!body)return config(current);if(stale)throw fail(409);return response(body)});
 await btn(e,'Edit route draft').event('click');
 for(const invalid of ['-1','65536','1.5','']){const input=field(e,'Priority for alpha / model-a');input.value=invalid;await input.event('input');assert.equal(btn(e,'Validate & preview').disabled,true);await btn(e,'Validate & preview').event('click')}
 assert.equal(calls.length,1);
 let input=field(e,'Priority for alpha / model-a');input.value='7';await input.event('input');
 await btn(e,'Validate & preview').event('click');
 assert.match(e.root.textContent,/Stale revision/);assert.equal(btn(e,'Validate & preview').disabled,true);
 await btn(e,'Validate & preview').event('click');assert.equal(calls.length,2);
 current=fresh;stale=false;await btn(e,'Reload config · discard draft').event('click');
 assert.equal(field(e,'Priority for alpha / model-a').value,'2');
 assert.match(e.root.textContent,new RegExp(fresh));assert.doesNotMatch(e.root.textContent,/Stale revision/);
 await btn(e,'Validate & preview').event('click');assert.equal(calls.at(-1)[1].revision,fresh);assert.match(e.root.textContent,/Draft matches the base revision. Nothing applied/);
});
test('unsupported endpoints, rejected and inconsistent server envelopes never look validated',async()=>{
 let e=editor(async()=>{throw fail(404)});await btn(e,'Edit route draft').event('click');assert.match(e.root.textContent,/Route-draft API unavailable/);assert.equal(e.isOpen(),false);
 for(const status of [400,404,405,503]){
  e=editor(async(path,s,b)=>{if(!b)return config();throw fail(status)});await btn(e,'Edit route draft').event('click');await btn(e,'Validate & preview').event('click');
  assert.doesNotMatch(e.root.textContent,/Server validated this exact draft/);
  if(status===400)assert.match(e.root.textContent,/Server rejected the draft/);
 }
 for(const props of [{applied:true},{revision:fresh},{valid:false},{selection:{id:'demo',source:'live',selected:null,candidates:[]}}, {selection:{id:'demo',source:'disk',selected:null,candidates:[]}}, {selection:{id:'demo',source:'live',selected:{account:'alpha',model:'model-a'},candidates:[{...clone(original.targets[0]),blocked:'review'},{...clone(original.targets[1]),blocked:null}]}},{selection:{id:'demo',source:'live',selected:null,candidates:original.targets.map(t=>({...t,blocked:null}))}},{selection:{id:'demo',source:'live',selected:{account:'beta',model:'model-b'},candidates:original.targets.map(t=>({...t,blocked:null}))}},{after:{...clone(original),access:'unpriced'}}]){
  e=editor(async(path,s,b)=>b?response(b,props):config());await btn(e,'Edit route draft').event('click');await btn(e,'Validate & preview').event('click');
  assert.match(e.root.textContent,/Could not verify/);assert.doesNotMatch(e.root.textContent,/server-validated/);
 }
});
test('destroy aborts pending preview and cannot expose a late success; auth refusal clears draft',async()=>{
 let release,signal;
 const e=editor(async(path,s,b)=>{if(!b)return config();signal=s;return await new Promise(resolve=>release=()=>resolve(response(b)))});
 await btn(e,'Edit route draft').event('click');
 const pending=btn(e,'Validate & preview').event('click');assert.ok(signal);e.destroy();assert.ok(signal.aborted);release();await pending;assert.equal(e.isOpen(),false);assert.doesNotMatch(e.root.textContent,/Server validated|model-b/);
 let unauthorized=false;const second=window.RRRouteEditor.create({routeId:'demo',request:async(path,s,b)=>{if(!b)return config();throw fail(401)},onUnauthorized:()=>{unauthorized=true}});
 await btn(second,'Edit route draft').event('click');await btn(second,'Validate & preview').event('click');assert.ok(unauthorized);assert.equal(second.isOpen(),false);
});
