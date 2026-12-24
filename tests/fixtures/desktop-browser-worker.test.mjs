import test from 'node:test';
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
const script=fileURLToPath(new URL('../../scripts/next-dev-claude-worker.mjs',import.meta.url));
const data=s=>'data:text/javascript,'+encodeURIComponent(s);
const sdk=data(`
 export function query({prompt,options}){
  let wake,done=false;const out=[];const push=m=>{out.push(m);wake?.()};
  (async()=>{
   for await(const message of prompt){
    const verdicts=[];for(const name of ['browser_inspect','browser_click','browser_fill','browser_scroll','browser_capture','arbitrary'])verdicts.push((await options.canUseTool('mcp__grimoire-browser-read__'+name,{})).behavior);
    verdicts.push((await options.canUseTool('Bash',{command:'echo never executed'})).behavior);
    const mine={user_message_uuid:message.uuid};
    push({type:'stream_event',...mine,event:{type:'content_block_delta',delta:{type:'text_delta',text:JSON.stringify(verdicts)}}});
    push({type:'result',subtype:'success',session_id:'mock-s',...mine});
   }
   done=true;wake?.();
  })();
  return {async setPermissionMode(){},async interrupt(){},async *[Symbol.asyncIterator](){while(true){while(out.length)yield out.shift();if(done)return;await new Promise(r=>wake=r);}}};
 }
`);
const hooks=data(`export async function resolve(specifier,context,next){if(specifier==='@anthropic-ai/claude-agent-sdk')return {url:${JSON.stringify(sdk)},shortCircuit:true};return next(specifier,context);}`);
const registration=data(`import {register} from 'node:module';register(${JSON.stringify(hooks)});`);
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>/^(PATH|SYSTEMROOT|WINDIR|COMSPEC|PATHEXT|TEMP|TMP)$/i.test(k)));
function worker(){
 const child=spawn(process.execPath,['--import',registration,script,'unused-fixture-cli'],{stdio:['pipe','pipe','ignore'],windowsHide:true,env});
 const exit=new Promise(resolve=>child.once('exit',code=>resolve(code)));
 const lines=createInterface({input:child.stdout})[Symbol.asyncIterator]();
 const send=f=>child.stdin.write(JSON.stringify(f)+'\n');
 async function until(type){const records=[];for(let i=0;i<100;i++){let timer;let r;try{r=await Promise.race([lines.next(),new Promise((_,reject)=>timer=setTimeout(()=>reject(Error('worker frame timeout')),5000))]);}finally{clearTimeout(timer)}if(r.done)throw Error('fixture worker exited');let f=JSON.parse(r.value);records.push(f);if(f.type===type)return records;}throw Error('too many fixture frames');}
 async function close(){if(child.exitCode===null){send({type:'close'});child.stdin.end();}let timer;try{return await Promise.race([exit,new Promise(resolve=>timer=setTimeout(()=>{child.kill();resolve(null)},5000))]);}finally{clearTimeout(timer)}}
 return {child,send,until,close,exit};
}
const valid={type:'turn',turnId:'r1',prompt:'fixture-verdict',permissionMode:'read_only',desktopBrowserLease:true,mcpServers:{'grimoire-browser-read':{type:'http',url:'http://127.0.0.1:12345/mcp',headers:{Authorization:'Bearer '+'a'.repeat(64)}}}};
const output=rows=>JSON.parse(rows.filter(x=>x.type==='delta').map(x=>x.text).join(''));
test('actual worker with SDK mock allows exact admitted browser tools and denies Bash, then refuses changed lease',async()=>{
 const w=worker();try{w.send(valid);assert.deepEqual(output(await w.until('turn_complete')),['allow','allow','allow','allow','allow','deny','deny']);
 w.send({type:'turn',turnId:'r2',prompt:'fixture-verdict',permissionMode:'read_only',mcpServers:{}});
 assert.equal((await w.until('worker_error')).at(-1).message,'Desktop Browser lease changed; provider session must reopen.');
 assert.equal(await w.exit,1);}finally{await w.close();}
});
test('actual worker with SDK mock denies reserved browser tools without explicit lease',async()=>{
 const w=worker();try{w.send({type:'turn',turnId:'r1',prompt:'fixture-verdict',permissionMode:'read_only',mcpServers:{}});assert.deepEqual(output(await w.until('turn_complete')),Array(7).fill('deny'));}finally{assert.equal(await w.close(),0);}
});
