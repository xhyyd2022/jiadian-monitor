import test from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { readFileSync } from 'node:fs';
const read = f => readFileSync(new URL('../src-tauri/src/'+f, import.meta.url), 'utf8');
const source = read('fps_groups.js').replace('__FPS_FIELDS__', JSON.stringify(['presentedFps','displayedFps','isFullscreen']));
const plain = v => JSON.parse(JSON.stringify(v));
function setup(post) {
  const queue = new Map(), events = {}, delays = new Map();
  const window = {dispatchEvent(){}, addEventListener(name,fn){events[name]=fn;}};
  const ctx = {window, CustomEvent:class {}, panelId:17, document:{getElementById:()=>null}, post,
    performance:{now:()=>0}, setTimeout(fn,ms){assert(!queue.has(fn.name)); queue.set(fn.name,fn);delays.set(fn.name,ms);}};
  vm.runInNewContext(source,ctx);
  return {window, events, ctx, queue, delays, sub:window.jiadianGroups.subscribe,
    tick(name) {const fn=queue.get(name);queue.delete(name);return fn();}};
}
test('full injected source is valid JS with the group bridge',()=>{
  const js=read('pipeline.rs').split('const JS: &str = r#"')[1].split('"#;')[0]
    .replace('/*__GROUPS__*/',source).replaceAll('__PANEL__','12').replaceAll('__BASE__','http://127.0.0.1:8766');
  assert.match(js,/jiadianGroups/);
  new vm.Script(js);
});
test('1 Hz per requested channel, unchanged data still delivered, no polling when idle',async()=>{
  let clock=0, requests=0, values=0, changes=0;
  const h=setup(async url=>{
    ++requests;clock+=80;
    return url.endsWith('/window')?{state:{windowMode:'windowed'},events:[],seq:1}:{displayedFps:60};
  });
  h.ctx.performance.now=()=>clock;
  for (const fn of ['groupPush','windowPush']) {await h.tick(fn);assert.equal(h.delays.get(fn),1000);}
  assert.equal(requests,0);
  const sub=h.sub('active',{fps:['displayedFps'],onData:()=>values++,onWindow:()=>changes++});
  for(let i=0;i<60;i++) {
    for(const fn of ['groupPush','windowPush']) {
      clock=i*1000+(fn==='groupPush'?0:175);
      await h.tick(fn);assert.equal(h.delays.get(fn),920);
    }
  }
  assert.deepEqual([requests,values,changes],[120,60,1]);
  sub.dispose();await h.tick('groupPush');await h.tick('windowPush');assert.equal(requests,120);
});
test('one merged request, isolated projections, zero and null preserved',async()=>{
  const requests=[], a=[], b=[];
  const h=setup(async (url,r)=>{assert.equal(url,'__BASE__/fps');requests.push(plain(r));return {presentedFps:0,displayedFps:null,Application:'extra'};});
  h.sub('a',{fps:['presentedFps'],onData:d=>a.push(plain(d))});
  const second=h.sub('b',{fps:['displayedFps'],onData:d=>b.push(plain(d))});
  await h.tick('groupPush');
  assert.deepEqual(requests,[{fields:['presentedFps','displayedFps'],panel:17}]);
  assert.deepEqual(a,[{presentedFps:0}]);assert.deepEqual(b,[{displayedFps:null}]);
  second.setVisible(false);await h.tick('groupPush');assert.deepEqual(requests[1].fields,['presentedFps']);
  h.events.pagehide();await h.tick('groupPush');assert.equal(requests.length,2);
});
test('page and 16 groups share one request per round without sharing private fields',async()=>{
  const calls=[], page=[], seen=[];
  const h=setup(async (url,body)=>{calls.push(plain(body));return {displayedFps:60,presentedFps:90};});
  h.ctx.document.getElementById=()=>({textContent:'{"fields":["displayedFps"]}'});
  h.window.__setFps=v=>page.push(plain(v));
  for(let i=0;i<16;i++)h.sub('g'+i,{fps:['presentedFps'],onData:v=>seen.push(plain(v))});
  for(let i=0;i<20;i++)await h.tick('groupPush');
  assert.equal(calls.length,20);assert.equal(seen.length,320);assert.equal(page.length,20);
  assert.deepEqual(h.window.__fps.displayedFps,60);
  assert(page.every(d=>Object.keys(d).join()==='displayedFps'));
  assert(seen.every(d=>Object.keys(d).join()==='presentedFps'));
});
test('a misspelled field cannot break another group or leak its data',async()=>{
  const sent=[], seen=[];
  const h=setup(async (_,r)=>{sent.push(plain(r.fields));return {displayedFps:72};});
  h.sub('bad',{fps:['displayFps','CPU'],onData:()=>seen.push('unexpected')});
  h.sub('good',{fps:['displayedFps','typo'],onData:d=>seen.push(plain(d))});
  await h.tick('groupPush');
  assert.deepEqual(sent,[['displayedFps']]);
  assert.deepEqual(seen,[{displayedFps:72}]);
});
test('slow FPS response cannot delay events, resurrect a replaced group or queue requests',async()=>{
  let finish; const got=[];
  const h=setup((url)=>url==='__BASE__/fps'?new Promise(resolve=>{finish=resolve;}):{seq:4,reset:true,state:{windowMode:'windowed'}});
  const old=h.sub('a',{fps:['presentedFps'],onData:()=>got.push('old')});
  const pending=h.tick('groupPush');assert(!h.queue.has('groupPush'));
  h.sub('a',{onWindow:s=>got.push(s.windowMode)});old.dispose();
  await h.tick('windowPush');finish({x:1});await pending;
  assert.deepEqual(got,['windowed']);
});
test('independent cursors, replay ordered changes and resume with current state',async()=>{
  const a=[],b=[],q=[];
  const h=setup((url,{since})=>{q.push(since);return q.length===1?{seq:1,state:{},reset:true}:
    {seq:3,state:{},reset:false,events:[{seq:2,state:{}},{seq:3,state:{}}]};});
  const g=h.sub('one',{onWindow:s=>a.push(s.seq)});await h.tick('windowPush');
  h.sub('two',{onWindow:s=>b.push(s.seq)});await h.tick('windowPush');
  g.setVisible(false);await h.tick('windowPush');g.setVisible(true);await h.tick('windowPush');
  assert.deepEqual(a,[1,2,3,3]);assert.deepEqual(b,[3]);assert.deepEqual(q,[null,1,3,3]);
});
test('only fps-request + __setFps call /fps, changing fields drops stale responses',async()=>{
  const calls=[],got=[];let finish;
  const h=setup((url,body)=>{calls.push([url,plain(body)]);return new Promise(resolve=>{finish=resolve;});});
  h.window.__setAdvanced=()=>assert.fail('unexpected advanced callback');
  h.ctx.document.getElementById=id=>id==='fps-request'?{textContent:'{"fields":["presentedFps"]}'}:null;
  await h.tick('groupPush');assert.equal(calls.length,0);
  h.window.__setFps=v=>got.push(plain(v));
  const pending=h.tick('groupPush');
  assert.deepEqual(calls,[['__BASE__/fps',{fields:['presentedFps'],panel:17}]]);
  h.ctx.document.getElementById=()=>null;finish({presentedFps:60});await pending;
  assert.deepEqual(got,[]);assert.equal(h.window.__fps,null);
  await h.tick('groupPush');assert.equal(calls.length,1);
  assert.doesNotMatch(source,/advanced|__setSlot|\/metrics/i);
});
