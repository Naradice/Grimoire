import test from 'node:test';
import assert from 'node:assert/strict';
import {browserLease, sameBrowserLease, isBrowserTool, allowBrowserTool, redactBrowserDiagnostic} from '../../scripts/desktop-browser-lease.mjs';
const auth='Bearer '+ 'a'.repeat(64);
const config={type:'http',url:'http://127.0.0.1:12345/mcp',headers:{Authorization:auth}};
const frame={permissionMode:'read_only',desktopBrowserLease:true,mcpServers:{'grimoire-browser-read':config}};
test('a lease is admitted only by the explicit validated per-turn frame',()=>{
 const l=browserLease(frame);assert.equal(l.url,config.url);assert.equal(l.auth,auth);
 assert.equal(browserLease({permissionMode:'read_only',mcpServers:{}}),null);
 assert.throws(()=>browserLease({...frame,desktopBrowserLease:false}));
 assert.throws(()=>browserLease({...frame,permissionMode:'full_access'}));
 for(const url of ['http://localhost:12345/mcp','https://127.0.0.1:12345/mcp','http://127.0.0.1:65536/mcp','http://127.0.0.1:12345/mcp?x=1','http://127.0.0.1:01234/mcp']){
  assert.throws(()=>browserLease({...frame,mcpServers:{'grimoire-browser-read':{...config,url}}}));
 }
 assert.throws(()=>browserLease({...frame,mcpServers:{'grimoire-browser-read':{...config,headers:{Authorization:auth,Other:'x'}}}}));
});
test('only fixed Browser tools during that human read-only turn',()=>{
 const l=browserLease(frame);const prefix='mcp__grimoire-browser-read__';
 for(const name of ['browser_inspect','browser_click','browser_fill','browser_scroll','browser_capture']){
  assert.ok(isBrowserTool(prefix+name));assert.ok(allowBrowserTool(prefix+name,l,true,'read_only'));
  assert.equal(allowBrowserTool(prefix+name,l,false,'read_only'),false);
  assert.equal(allowBrowserTool(prefix+name,null,true,'read_only'),false);
 }
 assert.equal(allowBrowserTool(prefix+'arbitrary',l,true,'read_only'),false);
 assert.equal(allowBrowserTool('Bash',l,true,'read_only'),false);
 assert.ok(sameBrowserLease(l,browserLease(frame)));assert.equal(sameBrowserLease(l,null),false);
 assert.equal(redactBrowserDiagnostic('failure '+auth+' '+auth.slice(7),l),'failure [browser capability] [browser capability]');
});
