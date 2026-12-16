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
let launch={};
const selection=()=>JSON.parse($('destination').value);
function describe(){
 const d=selection(),manual=d.mode==='worker'||d.mode==='split';
 const split=d.mode==='split'||(!d.mode&&launch.split);
 const remote=manual||(!d.mode&&launch.targets?.length);
 $('target').textContent=split?'Split inference':remote?'Remote':'Local';
 $('privacy').textContent=split?'Intermediate model data will be sent to the selected worker.':remote?'Prompts go to the selected workers. Send only data those workers may process.':'Prompts stay on this device.';
 $('jobs').hidden=!!split||!remote;
}
$('destination').onchange=describe;
function destinations(s){
 const sel=$('destination'),prev=sel.value;
 const options=[];
 if(s.split||s.targets?.length)options.push(new Option(s.split?'Split with '+s.split:'Selected group · '+s.targets.join(', '),'{}'));
 const local=JSON.stringify({mode:'local'});
 options.push(new Option('This device only',local));
 for(const p of s.peers){
  for(const mode of ['worker','split']){
   const title=mode==='worker'?'Run on ':'Split with ';
   options.push(new Option(title+p.name+' · '+p.fingerprint.slice(0,12),JSON.stringify({mode,name:p.name,pin:p.fingerprint})));
  }
 }
 sel.replaceChildren(...options);
 if(prev)sel.value=options.some(o=>o.value===prev)?prev:local;
 launch=s;describe();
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
 };
 const probe=node('button','Check status','soft');
 probe.onclick=async()=>{
  probe.disabled=true;
  try{
   const x=await call('/probe',{mode:'worker',name:p.name,pin:p.fingerprint});
   probe.textContent=x.online?x.free_cpus+' slots · '+x.free_memory_mib+' MiB · '+x.status_ms+' ms':'Unavailable or denied';
  }catch(e){message(e.message)}finally{probe.disabled=false}
 };
 row.append(name,probe,b);$('peers').append(row)
 }
 destinations(s);
 const prev=$('model').value;$('model').replaceChildren(...s.models.map(id=>new Option(id,id)));if(s.models.includes(prev))$('model').value=prev;
 message('');
 }catch(e){message(e.message)}finally{$('refresh').disabled=false}
}
async function run(path,data){
 if(pending)return;
 data.target=selection();$('destination').disabled=true;pending=new AbortController();$('response').hidden=false;$('output').textContent='Running…';$('cancel').hidden=false;
 $('where').textContent='Request in progress';const start=performance.now();
 try{
 const out=await call(path,data,pending.signal);
 $('where').textContent=(out.worker||'Job results')+' · '+Math.round(performance.now()-start)+' ms';
 $('output').textContent=Array.isArray(out)?JSON.stringify(out,null,2):out.text||'End of sequence';
 }catch(e){$('where').textContent='Request stopped';$('output').textContent=e.name==='AbortError'?'Request cancelled. Check worker state before retrying jobs.':e.message}
 finally{$('destination').disabled=false;pending=null;$('cancel').hidden=true;await refresh()}
}
$('pair').onsubmit=async e=>{
 e.preventDefault();
 const name=$('alias').value.trim(),address=$('address').value.trim(),fingerprint=$('fingerprint').value.trim().toLowerCase();
 if(!confirm('Did you independently verify this full fingerprint on '+name+' at '+address+'?\n\n'+fingerprint))return;
 try{await call('/pair',{name,address,fingerprint});$('pair').reset();await refresh()}catch(e){message(e.message)}
};
$('refresh').onclick=refresh;$('cancel').onclick=()=>pending?.abort();
$('generate').onsubmit=e=>{e.preventDefault();run('/generate',{model:$('model').value,prompt:$('prompt').value,max_tokens:$('tokens').valueAsNumber})};
$('jobs').onsubmit=e=>{e.preventDefault();if(confirm('Run these jobs on the selected workers?'))run('/jobs',{template:$('template').value,replicas:$('replicas').valueAsNumber})};
(async()=>{try{key=(await call('/session',{})).key;await refresh()}catch{message('Sign-in expired. Restart bolt-mesh desktop to get a new private link.')}})();
