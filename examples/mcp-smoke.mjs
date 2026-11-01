import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import assert from 'node:assert/strict';
const [executable,...args]=process.argv.slice(2);
if(!executable)throw new Error('Usage: node examples/mcp-smoke.mjs <bridge.exe> [bridge arguments]');
const child=spawn(executable,args,{stdio:['pipe','pipe','pipe'],windowsHide:true});
const pending=new Map();let sequence=0;
child.stderr.on('data',data=>process.stderr.write(data));
const lines=createInterface({input:child.stdout});
lines.on('line',line=>{const message=JSON.parse(line);const request=pending.get(message.id);if(!request)return;pending.delete(message.id);clearTimeout(request.timer);message.error?request.reject(new Error(JSON.stringify(message.error))):request.resolve(message.result);});
child.on('exit',code=>{for(const request of pending.values()){clearTimeout(request.timer);request.reject(new Error('MCP process exited: '+code));}pending.clear();});
const call=(method,params={})=>new Promise((resolve,reject)=>{const id=++sequence;const timer=setTimeout(()=>{pending.delete(id);reject(new Error('MCP timeout: '+method));},30000);pending.set(id,{resolve,reject,timer});child.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n');});
try{
 const info=await call('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'protocol-smoke',version:'1'}});
 assert.ok(info.serverInfo.name);
 child.stdin.write(JSON.stringify({jsonrpc:'2.0',method:'notifications/initialized'})+'\n');
 const list=await call('tools/list');assert.ok(list.tools.length);
 for(const name of ['app_status','resources_list','jobs_list']){assert.ok(list.tools.some(tool=>tool.name===name));const result=await call('tools/call',{name,arguments:{}});assert.notEqual(result.isError,true);}
 console.log(JSON.stringify({server:info.serverInfo,tools:list.tools.map(tool=>tool.name),maintenanceCalls:'passed'}));
}finally{child.stdin.end();setTimeout(()=>child.kill(),1000).unref();}
