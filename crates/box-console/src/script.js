(function(){
'use strict';
var d=document,root=d.documentElement;
function $(id){return d.getElementById(id)}
function on(target,kind,handle){target.addEventListener(kind,handle)}
function get(path,done){
var x=new XMLHttpRequest(),told=false;
function tell(data){if(!told){told=true;done(data)}}
x.open('GET',path);
x.timeout=4000;
x.onload=function(){var data=null;if(x.status===200){try{data=JSON.parse(x.responseText)}catch(e){}}tell(data)};
x.onerror=x.ontimeout=x.onabort=function(){tell(null)};
x.send();
}
var toast=$('toast'),hiding;
function say(text){
toast.textContent=text;toast.className='on';
clearTimeout(hiding);hiding=setTimeout(function(){toast.className=''},4000);
}
function lost(is){root.className=is?'js lost':'js'}
function words(seconds){
var minutes=Math.floor(seconds/60);seconds%=60;
return minutes?minutes+' 分 '+seconds+' 秒':seconds+' 秒';
}
function every(fetch){
var busy=false,timer;
function run(){
clearTimeout(timer);
if(busy||d.hidden)return;
busy=true;
fetch(function(){busy=false;timer=setTimeout(run,2000)});
}
on(d,'visibilitychange',run);
run();
return run;
}
lost(false);

var status=$('status'),pairing=$('pairing');
if(status&&pairing){
var last=null,poll;
setInterval(function(){
var left=$('left'),seconds=left?+left.getAttribute('data-left'):0;
if(seconds>0){left.setAttribute('data-left',seconds-1);left.textContent=words(seconds-1)}
},1000);
poll=every(function(done){get('/state',function(now){
done();
if(!now){lost(!(last&&last.applying));return}
lost(false);
if(!last||now.status!==last.status)status.innerHTML=now.status;
var left=$('left');
if(!last||now.pairing!==last.pairing||now.bonded!==last.bonded||now.name!==last.name||now.applying!==last.applying)pairing.innerHTML=now.pair;
else if(left&&Math.abs(now.left-left.getAttribute('data-left'))>1){left.setAttribute('data-left',now.left);left.textContent=words(now.left)}
if(last){
if(now.name!==last.name){d.title=now.name;d.querySelector('h1').textContent=now.name}
if(now.applying&&!last.applying)say('正在应用新的设定');
else if(!now.applying&&last.applying)say('新的设定已生效');
else if(now.pairing==='open'&&last.pairing!=='open')say('配对窗口已开启');
else if(now.pairing!=='open'&&last.pairing==='open')say(now.bonded&&now.bonded!==last.bonded?'已与「'+now.bonded+'」完成配对':'配对窗口已关闭');
}
last=now;
})});
on(pairing,'submit',function(event){
var form=event.target,button=form.querySelector('button'),x=new XMLHttpRequest();
event.preventDefault();
button.disabled=true;button.className+=' wait';
x.open('POST',form.getAttribute('action'));
x.setRequestHeader('Content-Type','application/x-www-form-urlencoded');
x.onloadend=function(){
button.disabled=false;button.className=button.className.replace(' wait','');
if(x.status!==200)say('操作未能送达，请重试');
poll();
};
x.send('');
});
}

var list=$('lines');
if(list){
var next=+list.getAttribute('data-next'),most=+list.getAttribute('data-most');
var pause=$('pause'),count=$('count'),paused=false,held=[];
function add(line){
var row=d.createElement('li'),at=d.createElement('b'),text=d.createElement('span'),empty=$('empty');
at.textContent=Math.floor(line[0]/10)+'.'+line[0]%10;
text.textContent=line[1];
row.className='new';row.appendChild(at);row.appendChild(text);
list.insertBefore(row,list.firstChild);
while(list.children.length>most)list.removeChild(list.lastElementChild);
if(empty)empty.parentNode.removeChild(empty);
}
function tally(){
count.textContent=list.children.length+' 行'+(held.length?'，另有 '+held.length+' 行尚未显示':'');
}
every(function(done){get('/lines?after='+next,function(now){
done();
lost(!now);
if(!now)return;
if(now.next<next){list.innerHTML='';held=[]}
next=now.next;
for(var i=0;i<now.lines.length;i++){if(paused)held.push(now.lines[i]);else add(now.lines[i])}
if(held.length>most)held=held.slice(held.length-most);
tally();
})});
on(pause,'click',function(){
paused=!paused;
pause.textContent=paused?'继续更新':'暂停更新';
if(!paused){for(var i=0;i<held.length;i++)add(held[i]);held=[]}
tally();
});
}

function watch(input,valid,meter){
if(!input)return;
var note=$(input.id+'-note'),button=input.form.querySelector('button'),used;
function trimmed(){return input.value.replace(/^\s+|\s+$/g,'')}
if(meter){used=d.createElement('b');used.textContent=meter(trimmed());note.appendChild(used)}
on(input,'input',function(){
var value=trimmed(),fits=valid(value),wrong=!fits&&input.value!=='';
if(used)used.textContent=meter(value);
note.className=wrong?'note flaw':'note';
if(wrong)input.setAttribute('aria-invalid','true');else input.removeAttribute('aria-invalid');
button.disabled=!fits;
});
on(input.form,'submit',function(){button.className+=' wait'});
}
function bytes(text){return unescape(encodeURIComponent(text)).length}
var name=$('name'),pin=$('pin');
watch(name,function(value){
return value!==''&&bytes(value)<=+name.getAttribute('maxlength')&&!/[\u0000-\u001f\u007f-\u009f]/.test(value);
},function(value){return bytes(value)+' / '+name.getAttribute('maxlength')+' 字节'});
watch(pin,function(value){return new RegExp('^'+pin.getAttribute('pattern')+'$').test(value)});
})();
