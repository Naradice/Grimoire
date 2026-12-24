// Actual isolated Core with a synthetic worker; no model or network provider.
// Run: node tests/fixtures/desktop-browser-admission.mjs <core-exe> <sha256> <new-proof.json>
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes,createHash} from 'node:crypto';
import {createInterface} from 'node:readline';
import {mkdir,mkdtemp,readFile,realpath,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
const [arg,sha,out]=process.argv.slice(2);assert.match(sha,/^[a-f0-9]{64}$/);assert.ok(out);
const exe=await realpath(arg),node=await realpath(process.execPath),worker=await realpath(fileURLToPath(new URL('./desktop-browser-admission-worker.mjs',import.meta.url)));
assert.equal(createHash('sha256').update(await readFile(exe)).digest('hex'),sha);
const parent=await realpath(tmpdir());const proof={status:'incomplete',coreExeSha256:sha,checks:[]};
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
async function timeout(p,ms){let timer;try{return await Promise.race([p,new Promise((_,reject)=>timer=setTimeout(()=>reject(Error('fixture timeout')),ms))]);}finally{clearTimeout(timer)}}
async function run(enabled){
 const temp=await mkdtemp(path.join(parent,'grimoire-browser-admission-'));const dbDir=path.join(temp,'Grimoire-next-dev','db'),vault=path.join(temp,'Grimoire-next-dev','vault'),config=path.join(temp,'Grimoire-next-dev','config','fixture');
 for(const dir of [dbDir,vault,config])await mkdir(dir,{recursive:true});
 const token=randomBytes(32).toString('hex'),leaseKey=randomBytes(32).toString('hex'),db=path.join(dbDir,'core.sqlite');
 const env={...Object.fromEntries(Object.entries(process.env).filter(([k])=>/^(PATH|SYSTEMROOT|WINDIR|COMSPEC|PATHEXT)$/i.test(k))),HOME:temp,USERPROFILE:temp,LOCALAPPDATA:temp,TEMP:temp,TMP:temp,TMPDIR:temp,GRIMOIRE_CORE_TOKEN:token,GRIMOIRE_CORE_A2A:'0',GRIMOIRE_CORE_DB_PATH:db,GRIMOIRE_CORE_VAULT_ROOT:vault,GRIMOIRE_CORE_CLAUDE_BIN:node,GRIMOIRE_CORE_NODE_BIN:node,GRIMOIRE_CORE_CLAUDE_WORKER:worker,CLAUDE_CONFIG_DIR:config,...(enabled?{GRIMOIRE_CORE_DESKTOP_BROWSER_LEASE:'1'}:{})};
 let core,exit,address,lines;const suffix=enabled?'enabled':'disabled';
 async function api(method,route,body,expected=200,auth=true){const r=await fetch('http://'+address+route,{method,redirect:'error',headers:{...(auth?{Authorization:'Bearer '+token}:{}),...(body!==undefined?{'Content-Type':'application/json'}:{})},...(body!==undefined?{body:JSON.stringify(body)}:{}),signal:AbortSignal.timeout(5000)});assert.equal(r.status,expected,route);return r.json().catch(()=>null);}
 const reserved={name:'grimoire-browser-read',type:'http',url:'http://127.0.0.1:12345/mcp',headers:{Authorization:'Bearer '+leaseKey}};
 const body={operationId:'fixture-lease',providerId:'claude',permissionMode:'read_only',prompt:'lease-fixture',mcpServers:[reserved]};
 try{
  core=spawn(exe,['127.0.0.1:0'],{cwd:temp,env,windowsHide:true,stdio:['ignore','pipe','ignore']});
  exit=new Promise(resolve=>{core.once('exit',(code,signal)=>resolve({code,signal}));core.once('error',()=>resolve({code:null,error:'SPAWN_FAILED'}))});
  lines=createInterface({input:core.stdout,crlfDelay:Infinity});address=await timeout(Promise.race([new Promise(r=>lines.once('line',r)),exit.then(()=>{throw Error('Core exited before ready')})]),20000);assert.match(address,/^127\.0\.0\.1:[1-9]\d{0,4}$/);
  const version=await api('GET','/version');assert.equal(version.capabilities.includes('desktop-browser-lease.v1'),enabled);
  await api('POST','/threads',{threadId:'alpha-lease-root'},201);
  await api('POST','/threads/alpha-lease-root/runs',body,401,false);
  if(!enabled){await api('POST','/threads/alpha-lease-root/runs',body,400);assert.equal((await api('GET','/snapshot')).runs.length,0);proof.checks.push('default-disabled-no-run');}
  else{
   await api('POST','/threads/alpha-lease-root/runs',{...body,mcpServers:[{...reserved,url:'http://localhost:12345/mcp'}]},400);
   await api('POST','/threads/alpha-lease-root/runs',{...body,permissionMode:'full_access'},400);
   await api('POST','/threads',{threadId:'alpha-lease-child',parentThreadId:'alpha-lease-root'},201);
   await api('POST','/threads/alpha-lease-child/runs',body,409);
   assert.equal((await api('GET','/snapshot')).runs.length,0);
   const r=await api('POST','/threads/alpha-lease-root/runs',body,201);
   async function completed(id,expect){for(let i=0;i<100;i++){const v=await api('GET','/runs/'+id+'?after=9007199254740991');if(['completed','failed','cancelled'].includes(v.status)){assert.equal(v.status,'completed');assert.equal(v.run.outputText,expect);return;}await sleep(100)}throw Error('run timeout')}
   await completed(r.run.id,'ADMITTED_BROWSER_FRAME');
   await api('POST','/threads',{threadId:'alpha-plain-root'},201);
   const plain=await api('POST','/threads/alpha-plain-root/runs',{operationId:'fixture-plain',providerId:'claude',permissionMode:'read_only',prompt:'ordinary-fixture',mcpServers:[]},201);
   await completed(plain.run.id,'ORDINARY_FRAME');assert.equal((await api('GET','/snapshot')).runs.length,2);
   proof.checks.push('enabled-root-only-admission-and-private-frame','ordinary-frame-has-no-browser-flag');
  }
 }finally{
  if(core){
   if(address)await api('POST','/admin/shutdown').catch(()=>{});
   let closed;try{closed=await timeout(exit,10000)}catch{core.kill();closed=await timeout(exit,5000).catch(()=>null)}
   lines?.close();proof[suffix+'Exit']=closed??{unconfirmed:true};
   if(closed?.code!==0)throw Error('Core fixture exit not confirmed');
  }
  // Scope verification before deleting only the new fixture root.
  const actual=await realpath(temp),rel=path.relative(parent,actual);assert.ok(rel.startsWith('grimoire-browser-admission-')&&!rel.includes(path.sep)&&!path.isAbsolute(rel));
  if(enabled){for(const name of [db,db+'-wal']){const bytes=await readFile(name).catch(e=>{if(e.code==='ENOENT')return null;throw e});if(bytes){assert.equal(bytes.includes(Buffer.from(leaseKey)),false);assert.equal(bytes.includes(Buffer.from(token)),false);}}proof.checks.push('no-clear-lease-key-in-db-or-wal');}
  await rm(temp,{recursive:true,force:true,maxRetries:4,retryDelay:200});proof[suffix+'Cleanup']='complete';
 }
}
try{await run(false);await run(true);proof.status='complete';}
catch(e){proof.error=String(e).split('\n')[0].replace(/[a-f0-9]{64}/gi,'[hex]').slice(0,250);process.exitCode=1;}
finally{await writeFile(out,JSON.stringify(proof,null,2),{flag:'wx'});console.log('Desktop Browser actual Core admission '+proof.status);}
