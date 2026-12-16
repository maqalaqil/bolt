'use strict';
const $=id=>document.getElementById(id);
const ticket=location.hash.slice(1);
history.replaceState(null,'','/');
let key='',pending;
const message=text=>{$('error').hidden=!text;$('error').textContent=text};
async function call(path,data,signal){
 const headers=key?{Authorization:'Bearer '+key}:{'X-Bolt-Ticket':ticket};
 const res=await fetch(path,{headers,method:data?'POST':'GET',body:data?JSON.stringify(data):undefined,signal,redirect:'error',credentials:'omit'});
 if(!res.ok)throw Error((await res.text()).slice(0,200));
 return res.json();
}
function node(tag,text,cls){const n=document.createElement(tag);n.textContent=text;if(cls)n.className=cls;return n}
function device(name,s,detail){
 const line=node('div','','device');
 const add=(main,label,cls)=>{const c=node('div','');c.append(node('strong',main,cls),node('small',label));line.append(c)};
 add(name,s?s.os+' / '+s.arch:'Unreachable or denied');
 if(s){add(s.free_cpus+' / '+s.cpus,'Free CPU slots');add(s.free_memory_mib+' MiB','Available budget');add(detail,s.completed_reservations+' reservations ended','online')}
 else add('Unavailable','Check status grant');
 $('devices').append(line);
}
async function refresh(){
 $('refresh').disabled=true;
 try{
 const s=await call('/state');
 $('state').hidden=false;$('devices').replaceChildren();$('peers').replaceChildren();$('pin').textContent=s.pin;
 device('This controller',s.local,'Ready');
 for(const x of s.reports)device(x.name,x.online?x:null,x.status_ms+' ms');
 for(const p of s.peers){
 const row=node('div','','row person'),name=node('div','');
 name.append(node('strong',p.name+' · '+p.address),node('small',(p.grants||[]).join(' · ')||'No incoming grants'),node('code',p.fingerprint));
 const b=node('button','Revoke','soft');b.onclick=async()=>{
 if(!confirm('Remove '+p.name+' from this device?'))return;
 try{await call('/revoke',{name:p.name});await refresh()}catch(e){message(e.message)}
 };row.append(name,b);$('peers').append(row)
 }
 const target=s.split?'Split with '+s.split:(s.targets||[]).join(', ');
 $('target').textContent=target||'This device only';
 $('privacy').textContent=s.split?'Intermediate model data will be sent to the selected worker.':target?'Prompts can be sent to any selected worker. Send only data those workers may process.':'Prompts stay here. Use --on or --split at launch to select trusted workers.';
 $('jobs').hidden=!s.targets?.length;
 const prev=$('model').value;$('model').replaceChildren(...s.models.map(id=>new Option(id,id)));if(s.models.includes(prev))$('model').value=prev;
 message('');
 }catch(e){message(e.message)}finally{$('refresh').disabled=false}
}
async function run(path,data){
 if(pending)return;
 pending=new AbortController();$('response').hidden=false;$('output').textContent='Running…';$('cancel').hidden=false;
 $('where').textContent='Request in progress';const start=performance.now();
 try{
 const out=await call(path,data,pending.signal);
 $('where').textContent=(out.worker||'Job results')+' · '+Math.round(performance.now()-start)+' ms';
 $('output').textContent=Array.isArray(out)?JSON.stringify(out,null,2):out.text||'End of sequence';
 }catch(e){$('where').textContent='Request stopped';$('output').textContent=e.name==='AbortError'?'Request cancelled. Check worker state before retrying jobs.':e.message}
 finally{pending=null;$('cancel').hidden=true;await refresh()}
}
$('refresh').onclick=refresh;$('cancel').onclick=()=>pending?.abort();
$('generate').onsubmit=e=>{e.preventDefault();run('/generate',{model:$('model').value,prompt:$('prompt').value,max_tokens:$('tokens').valueAsNumber})};
$('jobs').onsubmit=e=>{e.preventDefault();if(confirm('Run these jobs on the selected workers?'))run('/jobs',{template:$('template').value,replicas:$('replicas').valueAsNumber})};
(async()=>{try{key=(await call('/session',{})).key;await refresh()}catch{message('Sign-in expired. Restart bolt-mesh desktop to get a new private link.')}})();
