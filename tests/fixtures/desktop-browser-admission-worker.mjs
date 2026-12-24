// Fake SDK worker: only checks the Core's private per-turn capability flag.
import assert from 'node:assert/strict';
import {createInterface} from 'node:readline';
const send=v=>process.stdout.write(JSON.stringify(v)+'\n');
const lines=createInterface({input:process.stdin,crlfDelay:Infinity});
for await(const line of lines){
 try{
  const f=JSON.parse(line);
  assert.equal(f.type,'turn');assert.equal(f.permissionMode,'read_only');
  if(f.prompt==='lease-fixture'){
   assert.equal(f.desktopBrowserLease,true);const b=f.mcpServers['grimoire-browser-read'];assert.equal(b.type,'http');assert.match(b.url,/^http:\/\/127\.0\.0\.1:\d+\/mcp$/);assert.match(b.headers.Authorization,/^Bearer [a-f0-9]{64}$/);
  }else{assert.equal(f.prompt,'ordinary-fixture');assert.equal(f.desktopBrowserLease,undefined);assert.equal(f.mcpServers['grimoire-browser-read'],undefined);}
  const sessionId=f.resumeSessionId??('admission-fixture-'+process.pid);
  send({type:'session_bound',sessionId});send({type:'delta',text:f.prompt==='lease-fixture'?'ADMITTED_BROWSER_FRAME':'ORDINARY_FRAME'});send({type:'turn_complete',sessionId});
 }catch{send({type:'worker_error',code:'fixture_failed',message:'Browser admission fixture failed'});break;}
}
