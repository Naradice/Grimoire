// Prints the turns and tool calls the fake worker saw.
const lines=require('fs').readFileSync(require('path').join(require('./paths.cjs').HOME,'turns.ndjson'),'utf8').trim().split('\n').map(JSON.parse);
for (const e of lines) {
  if (e.event==='turn') console.log('TURN', e.threadId.slice(-9), 'resume='+(e.resume||'-'), e.servers.join(','), JSON.stringify(e.prompt.slice(0,220)));
  if (e.event==='tools') console.log('  tools', e.listed.map(s=>s.server+':'+s.tools.filter(t=>/task|thread|human/.test(t)).length).join(' '));
  if (e.event==='tool' && (e.name!=='report_task' || e.isError)) console.log('  call', e.name, e.isError, e.content.slice(0,200));
  if (e.event==='error'||e.event==='mcp-failed') console.log(e);
}
console.log('report_task ok:', lines.filter(e=>e.event==='tool'&&e.name==='report_task'&&!e.isError).length);
