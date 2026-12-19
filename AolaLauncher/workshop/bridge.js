window.addEventListener('DOMContentLoaded',()=>{
 const id=__TARGET__;
 document.querySelector('header small').textContent=id?'目标 #'+id:'仅制作';
 if(!id)return;
 const btn=document.createElement('button');
 btn.className='primary';btn.textContent='应用到 #'+id;
 document.getElementById('save').className='';
 document.querySelector('header').append(btn);
 const reset=()=>{btn.disabled=false;btn.textContent='应用到 #'+id};
 chrome.webview.addEventListener('message',e=>{
 if(e.data.startsWith('3D_'))return;reset();const ok=e.data.startsWith('OK ');
 message(e.data.slice(ok?3:4),ok?'改模已生效':'未能应用');
 });
 btn.onclick=run(async()=>{
 const files=build();
 if(!confirm('将「'+pack.m.name+'」应用到亚比 #'+id+'？已有的自定义改模绑定会被替换。'))return;
 btn.disabled=true;btn.textContent='正在应用…';
 try{
 const data=await new Promise((resolve,reject)=>{
 const r=new FileReader();r.onload=()=>resolve(r.result.split(',')[1]);r.onerror=()=>reject(r.error);r.readAsDataURL(zip(files));
 });
 chrome.webview.postMessage(data);
 }catch(e){reset();throw e}
 });
});