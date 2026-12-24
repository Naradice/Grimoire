// Reserved native Desktop Browser lease. This is per human owner's run,
 // not a general MCP exemption. Never logs the configuration.
export const DESKTOP_BROWSER_SERVER = 'grimoire-browser-read';
const PREFIX = 'mcp__' + DESKTOP_BROWSER_SERVER + '__';
const TOOLS = new Set(['browser_inspect','browser_click','browser_fill','browser_scroll','browser_capture'].map(n=>PREFIX+n));
export function browserLease(frame) {
  const config=frame.mcpServers?.[DESKTOP_BROWSER_SERVER];
  if (!config && frame.desktopBrowserLease !== true) return null;
  if (frame.desktopBrowserLease !== true || frame.permissionMode !== 'read_only' || !config)
    throw Error('Desktop Browser capability is not authorized');
  const url=config.url;
  const port=typeof url==='string'? /^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/mcp$/.exec(url)?.[1]:null;
  const auth=config.headers?.Authorization;
  if (config.type!=='http'||!port||Number(port)>65535||!config.headers||Object.keys(config.headers).length!==1
      ||typeof auth!=='string'||!/^Bearer [a-fA-F0-9]{64}$/.test(auth)
      ||Object.keys(config).some(k=>!['type','url','headers'].includes(k)))
    throw Error('Invalid Desktop Browser capability');
  return {url,auth};
}
export function sameBrowserLease(a,b) {return a===null&&b===null||!!(a&&b&&a.url===b.url&&a.auth===b.auth);}
export function isBrowserTool(name) {return typeof name==='string'&&name.startsWith(PREFIX);}
export function allowBrowserTool(name,lease,humanTurn,mode) {
  return !!lease&&humanTurn&&mode==='read_only'&&TOOLS.has(name);
}
export function redactBrowserDiagnostic(reason,...leases) {
  if(typeof reason!=='string')return reason;
  for(const lease of leases){if(lease?.auth){reason=reason.replaceAll(lease.auth,'[browser capability]').replaceAll(lease.auth.slice(7),'[browser capability]');}}
  return reason;
}
