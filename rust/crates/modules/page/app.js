var app=document.getElementById('app'),box=document.getElementById('player'),bar=document.getElementById('save'),note=document.getElementById('msg');
function $(s){return document.querySelector(s)}
function esc(s){return String(s==null?'':s).replace(/[&<>"']/g,function(c){return '&#'+c.charCodeAt(0)+';'})}
function load(k,d){try{var v=localStorage.getItem('ts.'+k);return v===null?d:JSON.parse(v)}catch(e){return d}}
function keep(k,v){try{localStorage.setItem('ts.'+k,JSON.stringify(v))}catch(e){}}
var UA=navigator.userAgent,ANDROID=/Android/.test(UA);

/* Что видно сейчас. list — раздачи целиком, live — их скорости, conf — настройки сервера, edit — несохранённые правки. */
var S={dl:null,dlt:0,chk:null,upd:null,list:null,live:{},cache:null,mem:0,down:0,off:false,conf:null,mods:[],modsOk:false,langs:[],edit:{},bad:{},
open:'',set:false,man:null,mq:'',q:'',fq:'',cat:'',season:{},allf:false,hint:{},hints:load('hints',false),grp:load('grp',{modules:true}),
offer:false,pw:false,pu:'admin',pp:'',more:false,an:'',ap:'',ac:'',seen:[],found:null,busy:'',ren:false,sure:'',tracks:{},test:{},net:'',mres:[],kept:false,ask:null,lines:'',src:'',fsort:'',fmax:60,tz:[],tzf:{},tzr:{},waf:null,wafe:{},map:false,mapd:null,mapt:0,ver:''};
var LS={lang:load('lang',/^(ru|uk|be)/.test(navigator.language)?'ru':'en'),theme:load('theme',load('dark',false)?'dark':''),posters:load('posters',false),sort:load('sort',''),player:load('player',ANDROID?'android':'')};
var SYS=window.matchMedia&&matchMedia('(prefers-color-scheme:dark)');
/* постеры из TMDB: a — при добавлении, r — в «Изменить». l — предложенные, t — постер выбрал человек, n — номер запроса, e — почему пусто */
var PK={a:{l:[],n:0},r:{l:[],n:0}},PL='';
var L=LANG[LS.lang]||LANG.en,rev='',timer=0,scrollAt=0;

function api(url,body,opt){
opt=opt||{};opt.headers={'X-Lang':LS.lang};if(body!==undefined){opt.method='POST';if(body instanceof FormData)opt.body=body;else{opt.body=JSON.stringify(body);opt.headers['Content-Type']='application/json'}}
return fetch(url,opt).then(function(r){return r.text().then(function(t){var d=null;try{d=t?JSON.parse(t):null}catch(e){}
if(!r.ok){var e=new Error(r.status===403&&d&&/other sites/.test(d.error)?L.noref:d&&d.error||r.status+' '+r.statusText);e.status=r.status;e.data=d;throw e}return d})})}
function tor(action,o){o=o||{};o.action=action;return api('/torrents',o)}
function mod(id){return S.mods.some(function(m){return m.id===id&&m.enabled&&m.state!=='failed'&&m.state!=='unavailable'})}
function cur(){return (S.list||[]).filter(function(t){return t.hash===S.open})[0]}
var mt;function msg(s,bad){note.textContent=s;note.hidden=false;clearTimeout(mt);mt=setTimeout(function(){note.hidden=true},bad?6000:2500)}
function fail(e){msg(e instanceof TypeError?L.offline:e.message,true)}

function num(n){n=n<10&&n%1?Math.round(n*10)/10:Math.round(n);return String(n).replace('.',L.comma)}
function size(n){if(!n)return '';for(var i=0;n>=1024&&i<4;i++)n/=1024;return num(n>=100?n:Math.round(n*10)/10)+' '+L.units[i]}
function rate(n){n=(n||0)*8/1e6;return num(n>=10?n:Math.round(n*10)/10)+' '+L.mbit}

/* файлы раздачи: у открытой — из сервера, у закрытой — из сохранённых данных */
function files(t){if(t.file_stats&&t.file_stats.length)return t.file_stats;if(t._f===undefined){try{t._f=JSON.parse(t.data).TorrServer.Files.filter(function(f){return f&&typeof f.path==='string'&&encodeURIComponent(f.path)&&(f.id=+f.id)})}catch(e){t._f=[]}}return t._f}
var VID=/\.(mkv|mp4|avi|m4v|mov|ts|m2ts|mts|webm|wmv|mpe?g|vob|flv|3gp|ogv|divx|iso)$/i,AUD=/\.(mp3|flac|m4a|aac|ogg|opus|wav|wma|ape|alac|dsf|dff|mka)$/i;
function playable(f){return VID.test(f.path)||AUD.test(f.path)}
function dir(f){return f.path.split('/').slice(0,-1).join(' / ')}
function base(p){return p.split('/').pop()}
function season(f){var m=/s(\d{1,2})[ ._-]*e\d{1,3}/i.exec(base(f.path))||/(?:season|сезон)[ ._-]*(\d{1,2})/i.exec(f.path)||/(\d{1,2})[ ._-]*(?:season|сезон)/i.exec(f.path);return m?+m[1]:0}
function link(t,f){return location.origin+'/stream/'+encodeURIComponent(base(f.path))+'?link='+t.hash+'&index='+f.id+'&play'}
var MB='';if(location.protocol==='https:')fetch('/mediabase').then(function(r){return r.json()}).then(function(d){MB=d.base}).catch(function(){});
function ext(u){return MB?u.replace(location.origin,MB):u}
function outer(u,name){u=ext(u);var e=encodeURIComponent(u);switch(LS.player){
case 'android':return 'intent://'+u.replace(/^https?:\/\//,'')+'#Intent;action=android.intent.action.VIEW;scheme='+u.split(':')[0]+';type='+(AUD.test(name)?'audio':'video')+'/*;end';
case 'vlc':return /iPhone|iPad/.test(UA)?'vlc-x-callback://x-callback-url/stream?url='+e:'vlc://'+u;
case 'infuse':return 'infuse://x-callback-url/play?url='+e;case 'senplayer':return 'senplayer://x-callback-url/play?url='+e;case 'iina':return 'iina://weblink?url='+e}return ''}
var PLAYERS={android:'app',vlc:'VLC',infuse:'Infuse',senplayer:'SenPlayer',iina:'IINA'};
function pname(){return LS.player==='android'?L.app:PLAYERS[LS.player]}

/* кусочки разметки */
function b(a,s,c,x){return '<button type="button" class="'+(c||'')+'" data-a="'+esc(a)+'"'+(x||'')+'>'+s+'</button>'}
function hb(k){return S.hints?'<span></span>':b('hint:'+k,'<span>?</span>','q',' aria-expanded="'+!!S.hint[k]+'" aria-label="'+L.hint+'"')}
function ht(k,s){return S.hints||S.hint[k]?'<p class="h">'+esc(s)+'</p>':''}
function opts(list,v){return list.map(function(o){return '<option value="'+esc(o[0])+'"'+(o[0]===v?' selected':'')+'>'+esc(o[1])+'</option>'}).join('')}
function sec(k,n,h,open){return h?'<section>'+b('grp:'+k,esc(n)+'<span aria-hidden="true">'+(open?'−':'+')+'</span>','gh',' aria-expanded="'+!!open+'"')+(open?'<div class="gb">'+h+'</div>':'')+'</section>':''}
function hit(){var q=S.q.trim().toLowerCase();return [].concat.apply([],arguments).join(' ').toLowerCase().indexOf(q)>=0}
var CATS=['movie','tv','music','other'];
/* категория бывает и своя: её ставят приложения. Свои — из списка раздач; v остаётся, даже если такой уже нет */
function cname(c){return CATS.indexOf(c)<0?c||'':L.cats[c]}
function cats(none,v){var l=CATS.slice();(S.list||[]).map(function(t){return t.category}).concat(v).forEach(function(c){if(c&&c!=='-'&&l.indexOf(c)<0)l.push(c)});return [['',none]].concat(l.map(function(c){return [c,cname(c)]}))}

/* пароль при первом входе: вопрос один раз, потом поля; не ввели — ничего не меняется */
function offer(){var i=function(k,s,v){s=esc(s);return '<input id="'+k+'" class="g" value="'+esc(v)+'" placeholder="'+s+'" aria-label="'+s+'" autocapitalize="off" autocomplete="off" spellcheck="false">'};
return S.pw?'<form id="pw" class="box"><p>'+L.pwh+'</p><div class="row">'+i('pu',L.s['password.user'][0],S.pu)+i('pp',L.s['password.password'][0],S.pp)+'</div><button class="p">'+L.save+'</button> '+b('pwno',L.cancel)+'</form>':S.offer?'<div class="box"><p>'+L.pwask+'</p>'+b('pwon',L.pwyes,'p')+' '+b('pwlater',L.pwlater)+'</div>':''}
/* браузер запоминает пароль сам, иначе следующий же запрос открыл бы его окно входа */
function signin(u,p){return new Promise(function(ok){var x=new XMLHttpRequest();x.open('GET','/state',true,u,p);x.onloadend=ok;x.send()})}

/* где искать: каждый сервер Torznab по отдельности и Rutor. Номер — место в списке сервера, свой из файла идёт последним */
function own(){var u='';S.mods.forEach(function(m){if(m.id==='search_torznab')(m.settings||[]).forEach(function(x){if(x.key==='url')u=x.value||''})});return u}
function hname(u){return String(u||'').split(/[?#]/)[0].replace(/^\w+:\/\//,'').replace(/^.*@/,'').split('/')[0]}
function srcs(){var l=[];if(mod('search_torznab')){S.tz.concat(own()?[{Host:own()}]:[]).forEach(function(t,i){l.push([String(i),t.Name||hname(t.Host)])})}if(mod('search_rutor'))l.push(['rutor','Rutor']);return l}
function bytes(v){var m=/([\d.,]+)\s*([KMGT]?)i?B?/i.exec(v||'');return m?parseFloat(m[1].replace(',','.'))*Math.pow(1024,' KMGT'.indexOf(m[2].toUpperCase()||' ')):0}
function order(l){var k={'':function(r){return +r.Seed||0},peers:function(r){return +r.Peer||0},big:function(r){return bytes(r.Size)},small:function(r){return -bytes(r.Size)||-1e18}}[S.fsort];return l.map(function(r,i){return [k(r),i,r]}).sort(function(a,z){return z[0]-a[0]||a[1]-z[1]}).map(function(x){return x[2]})}
function addForm(){var s=mod('search_torznab')||mod('search_rutor'),p=s?L.phs:L.ph,from=srcs();
return '<form id="add" class="row"><input id="link" class="g" placeholder="'+p+'" aria-label="'+p+'" autocomplete="off" autocapitalize="off"><button class="p">'+L.add+'</button>'+(from.length>1?'<select id="src" aria-label="'+L.where+'">'+opts([['',L.everywhere]].concat(from),S.src)+'</select>':'')+b('file',L.file)+'<input id="file" type="file" accept=".torrent" multiple hidden>'+hb('add')+'</form>'+ht('add',L.addh)+b('more',L.more+' '+(S.more?'−':'+'),'z',' aria-expanded="'+S.more+'"')+
(S.more?'<div class="row"><input id="an" class="g" value="'+esc(S.an)+'" placeholder="'+L.name+'" aria-label="'+L.name+'"><select id="ac" class="g" aria-label="'+L.category+'">'+opts(cats(L.nocat,S.ac),S.ac)+'</select><input id="ap" class="g" type="url" value="'+esc(S.ap)+'" placeholder="'+L.poster+'" aria-label="'+L.poster+'"></div>'+(mod('tmdb')?'<div id="pka"></div>':'')+'<p class="h">'+L.moreh+'</p>':'')+
(S.busy==='find'?'<p class="dim">'+L.finding+'</p>':'')+(S.found?'<div class="row"><h2 class="g">'+(S.found.length?L.found:L.none)+'</h2>'+(S.found.length>1?'<select id="fsort" aria-label="'+L.sort+'">'+opts([['',L.byseeds],['peers',L.bypeers],['big',L.bybig],['small',L.bysmall]],S.fsort)+'</select>':'')+b('unfind',L.close)+'</div>'+S.found.slice(0,S.fmax).map(function(r,i){return '<div class="f"><span class="n">'+esc(r.Title)+' <span class="dim">'+esc(r.Size)+', ↑'+(+r.Seed||0)+', '+L.tpeers+' '+(+r.Peer||0)+(r.Tracker?', '+esc(r.Tracker):'')+'</span></span>'+b('take:'+i,L.add)+'</div>'}).join('')+(S.found.length>S.fmax?b('fmore',L.showmore+' ('+(S.found.length-S.fmax)+')','z'):''):'')}
function filterBar(){var l=S.list||[],c=!!S.cat||l.some(function(t){return t.category});if(l.length<2&&!c&&!S.fq)return '';
return '<div class="row flt">'+(l.length>10||S.fq?'<input id="fq" type="search" class="g" value="'+esc(S.fq)+'" placeholder="'+L.filtert+'" aria-label="'+L.filtert+'">':'')+(c?'<select id="cat" class="g" aria-label="'+L.category+'">'+opts(cats(L.all,S.cat).concat([['-',L.nocat]]),S.cat)+'</select>':'')+(l.length>1?'<select id="sort" class="g" aria-label="'+L.sort+'">'+opts([['',L.sortnew],['abc',L.sortabc]],LS.sort)+'</select>':'')+'</div>'}
function tname(t){return t.title||t.name||t.hash}
function rows(){if(!S.list)return '<p class="h">'+(S.off?L.offline:L.loading)+'</p>';if(!S.list.length)return '<p class="h">'+L.nothing+'</p>';
var q=S.fq.trim().toLowerCase(),l=S.list.filter(function(t){return (!S.cat||(S.cat==='-'?!t.category:t.category===S.cat))&&(!q||((t.title||'')+' '+(t.name||'')).toLowerCase().indexOf(q)>=0)});
if(LS.sort==='abc')l.sort(function(a,z){return tname(a).localeCompare(tname(z),LS.lang,{numeric:true})||(a.hash<z.hash?-1:1)});
return l.map(function(t){return '<button type="button" class="t" data-a="open:'+t.hash+'"'+(S.open===t.hash&&!S.set?' aria-current="true"':'')+'>'+(LS.posters&&/^https?:/i.test(t.poster)?'<img loading="lazy" alt="" src="'+esc(t.poster)+'">':'')+'<span class="n">'+esc(t.title||t.name||t.hash)+'</span><span class="r">'+size(t.torrent_size)+'<br><span data-l="'+t.hash+'"></span></span></button>'}).join('')||'<p class="h">'+L.none+'</p>'}

function file(t,f){var u=link(t,f),o=outer(u,f.path),k=t.hash+':'+f.id,v=S.seen.indexOf(f.id)>=0,tr=S.tracks[k];
return '<div class="f">'+(mod('viewed')&&playable(f)?'<input type="checkbox" data-seen="'+f.id+'" aria-label="'+L.seen+': '+esc(base(f.path))+'"'+(v?' checked':'')+'>':'')+'<span class="n">'+esc(base(f.path))+' <span class="dim">'+size(f.length)+'</span></span><span class="a">'+
(playable(f)?b('play:'+f.id,L.watch)+(o?'<a href="'+esc(o)+'">'+pname()+'</a>':''):'')+b('copy:'+f.id,L.link)+(playable(f)?b('early:'+f.id,L.early):'')+(mod('mediainfo')&&playable(f)?b('probe:'+f.id,L.tracks):'')+(S.dl&&S.dl.path?(function(d){d=d&&d.files.filter(function(x){return x.id===f.id})[0];return d?'<span class="dim">'+(d.done?L.dlhere:L.dlwait)+'</span>':b('dlone:'+f.id,L.dl)})(dlof(t.hash)):'')+(S.allf||!playable(f)?'<a href="'+esc(link(t,f))+'&amp;download" download="'+esc(base(f.path))+'">'+L.get+'</a>':'')+'</span>'+(tr?'<p class="h">'+esc(tr)+'</p>':'')+'</div>'}
/* скачивание в файлы: dl — ответ /downloads */
function dlof(h){return S.dl&&S.dl.list.filter(function(r){return r.hash===h})[0]}
function dlword(r){var c=r.checking!=null,p=r.size?Math.floor(r.have*100/r.size):100;
return r.info===false&&!r.error?L.dlnow.info:r.error&&!c?L.dlwhy[r.why]||r.error:c?L.checking:(r.state==='seed'?L.dlseed+(r.up?', '+L.dlup+' '+size(r.up):''):r.state==='done'?L.dldone:p+'% '+L.dlof+' '+size(r.size)+(r.state==='paused'?', '+L.dlpaused:r.loading?'':', '+L.dlqueue))}
/* ответ, который спросили до последнего действия, уже устарел */
var DLN=0,DLQ=Promise.resolve();
function dlload(){var n=DLN;return api('/downloads').then(function(d){if(n===DLN)dlset(d);return true},function(){})}
function dlset(d){var k=function(x){return x?JSON.stringify([x.path,x.list.map(function(r){return [r.hash,r.state,r.why,r.checking!=null,r.have>0,r.files.map(function(f){return f.done})]})]):''},o=k(S.dl);if(d)d.list.forEach(dlfix);S.dl=d;S.dlt=Date.now();
if(S.page)return dlpaint();if(o!==k(d)&&!S.set)return draw();[].forEach.call(document.querySelectorAll('[data-dl]'),function(e){var r=dlof(e.getAttribute('data-dl'));if(r)put(e,dlword(r))})}
/* действия идут по одному, o бывает и функцией: набор файлов считаем, когда ответ на прошлое действие уже есть */
function dlfail(e){if(e.data&&e.data.exists)msg(fill(L.dlexists,{file:e.data.exists}),true);else fail(e)}
function dldo(a,o){S.sure='';var run=function(){var q=typeof o==='function'?o():o;if(!q)return;q.action=a;return api('/downloads',q).then(function(d){DLN++;dlset(d);return d},function(e){DLN++;var x=$('#dld');if(x)x._h='';return dlload().then(function(){var r=dlof(q.hash),s=function(l){return l.slice().sort().join()};if(q.was&&r&&e.status===409&&s(dlids(r))!==s(q.was))msg(L.dlchanged,true);else if(e.data&&e.data.lost)S.sure='dllost:'+q.hash;else dlfail(e);if(e.data&&e.data.stays)return e.data})}).then(function(d){S.page?dlpaint():draw();return d})};
return a==='add'?run():DLQ=DLQ.then(run)}
function tested(h){var r=S.test[h];return S.sure==='test'?'<div class="box"><p>'+L.testh+'</p>'+b('test',L.go,'p')+' '+b('notest',L.cancel)+'</div>':r?'<p class="h" role="status">'+(r===1?L.testing:L.avg+' '+rate(r.average)+', '+L.best+' '+rate(r.best)+', '+L.tpeers+' '+r.peers+'.')+'</p>':''}
/* удаление раздачи, у которой что-то скачано в файлы: сперва вопрос про них. Пропали или пока неизвестно — тоже вопрос, если мы
их заводили: made */
function delhas(r){return !!r&&(r.files.some(function(f){return f.done||f.have})||r.made&&(dlblind(r)||dlbad(r)))}
/* «Отменить» — первой: докачался файл, и кнопок стало больше, но «стереть» под палец не попадёт */
function delbox(h){var r=dlof(h),n,some;if(!r)return '';n={name:esc(r.title),size:size(r.have)};
if(S.sure==='dllost:'+h)return '<div class="box" role="alert"><p>'+fill(L.dllost,n)+'</p><div class="row">'+b('delgo:list',L.dlforget,'d')+b('delno',L.cancel)+'</div></div>';
if(S.sure!=='delf')return '';some=!r.have||r.files.some(function(f){return !f.done});
return '<div class="box" role="alert"><p>'+fill(r.have?L.delask:L.delblind,n)+(some?' '+L.delpart:'')+'</p><div class="row">'+b('delno',L.cancel)+(!r.have||r.files.some(function(f){return f.done})?b('delgo:keep',some?L.delsome:L.delkeep,'p'):'')+b('delgo:wipe',L.delwipe,'d')+'</div></div>'}
function delask(){S.sure='delf';draw();var x=$('[data-a=delno]');if(x)x.focus()}
/* сначала загрузка: не вышло (диск отключён) — раздача остаётся в списке */
function delrun(h,how){var r=dlof(h);S.sure='';draw();(r?dldo('remove',{hash:h,erase:how==='wipe',forget:how==='list'}):Promise.resolve(true)).then(function(d){if(!d){if(S.open!==h&&S.sure==='dllost:'+h){S.sure='';msg(fill(L.dllost,{name:r.title}),true)}return}
return tor('rem',{hash:h}).then(function(){if(!d.stays)msg(how==='keep'||how==='list'?L.delkept:L.deleted);rev='';S.list=(S.list||[]).filter(function(t){return t.hash!==h});if(S.open===h)go('');else draw()})}).catch(fail)}
/* «Удалить все раздачи»: чьи файлы есть на диске. Списка раздач ещё нет — считаем все загрузки. wiped — что вышло */
function wipel(){var h={};(S.list||[]).forEach(function(t){h[t.hash]=1});return (S.dl?S.dl.list:[]).filter(function(r){return (!S.list||h[r.hash])&&delhas(r)})}
/* о каких загрузках спросили: другой в списке раздач нет, и о ней надо сказать, а не стереть */
function wipeall(){var h={};(S.list||[]).forEach(function(t){h[t.hash]=1});return (S.dl?S.dl.list:[]).filter(function(r){return !S.list||h[r.hash]}).map(function(r){return r.hash})}
function wipenames(l){return l.slice(0,10).join('; ')+(l.length>10?'; '+fill(L.wipemore,{count:l.length-10}):'')}
function wipesay(x){var n=function(y){return x.kept.filter(function(r){return !r.lost===!y}).map(function(r){return r.title+(y?'':' ('+r.error+')')})},a=n(true),z=n(false);
return [fill(L.wipedn,{count:x.count})].concat(a.length?fill(L.wipelost,{names:wipenames(a)}):[],z.length?fill(L.wipekept,{names:wipenames(z)}):[],x.stays.length?fill(L.wipestays,{names:wipenames(x.stays)}):[])}
function wipebox(){var l,blind,some,x=S.wiped;
if(S.sure==='wiped')return '<div class="box" role="alert">'+wipesay(x).map(function(p){return '<p>'+esc(p)+'</p>'}).join('')+'<div class="row">'+b('delno',L.close)+(x.kept.some(function(r){return r.lost})?b('wipego:list',L.dlforget,'d'):'')+'</div></div>';
if(S.sure!=='wipef')return '';S.wipek=wipeall();l=wipel();blind=l.some(function(r){return !r.have});some=blind||l.some(function(r){return r.files.some(function(f){return !f.done})});
return '<div class="box" role="alert"><p>'+fill(blind?L.wipeblind:L.wipeask,{count:l.length,size:size(l.reduce(function(a,r){return a+r.have},0))})+(some?' '+L.delpart:'')+'</p><div class="row">'+b('delno',L.cancel)+(blind||l.some(function(r){return r.files.some(function(f){return f.done})})?b('wipego:keep',some?L.delsome:L.delkeep,'p'):'')+b('wipego:wipe',L.delwipe,'d')+'</div></div>'}
function wipeask(k){S.sure=k;draw();var x=$('[data-a=delno]');if(x)x.focus()}
/* одним запросом: закроют страницу на полпути — сервер доделает */
function wiperun(how){var q={action:'remove_all',erase:how==='wipe',forget:how==='list'};if(how==='list')q.hashes=S.wiped.kept.filter(function(r){return r.lost}).map(function(r){return r.hash});else q.known=how?S.wipek:wipeall();S.sure='';S.wiping=true;draw();
DLQ=DLQ.then(function(){return api('/downloads',q)}).then(function(d){var x=d.removed,left={};S.wiping=false;var here=!S.sure&&$('[data-a=wipe]');DLN++;dlset(d);x.kept.forEach(function(r){left[r.hash]=1});rev='';S.wiped=x;S.list=(S.list||[]).filter(function(t){return left[t.hash]||q.hashes&&q.hashes.indexOf(t.hash)<0});
if(!x.kept.length&&!x.stays.length)msg(how==='keep'||how==='list'?L.delkept:L.deleted);else if(here)return wipeask('wiped');else msg(wipesay(x).join(' '),true);
if(S.open&&!cur())go('');else draw()},function(e){S.wiping=false;fail(e);draw();return dlload()}).then(poll)}
function detail(t){var all=files(t),pl=all.filter(playable),l=S.allf||!pl.length?all:pl,ss=[],s;
l.forEach(function(f){var n=season(f);if(n&&ss.indexOf(n)<0)ss.push(n)});ss.sort(function(a,z){return a-z});
if(ss.length>1&&!S.allf){s=S.season[t.hash]||ss[0];l=l.filter(function(f){return season(f)===s||!season(f)})}
var first=l.filter(playable).filter(function(f){return S.seen.indexOf(f.id)<0})[0]||l.filter(playable)[0],busy=t.stat===1&&!all.length;
return '<h1>'+esc(t.title||t.name||t.hash)+'</h1><div class="row"><span class="dim">'+esc([size(t.torrent_size),cname(t.category)].filter(Boolean).join(', '))+'</span>'+hb('act')+'</div>'+ht('act',L.acth)+'<p id="lost" class="err" role="alert" hidden></p><div id="live"></div><div data-live>'+b('map',L.map+' '+(S.map?'−':'+'),'z',' aria-expanded="'+S.map+'"')+'</div>'+(S.map?'<div id="map" hidden><canvas role="img" aria-label="'+L.map+'"></canvas><p class="h"></p></div>':'')+'<div class="row">'+
(first?b('play:'+first.id,L.watch,'p')+(outer('http://x',first.path)?'<a class="b" href="'+esc(outer(link(t,first),first.path))+'">'+pname()+'</a>':''):'')+
(all.length?'<a class="b" href="/stream/'+encodeURIComponent((t.title||'playlist').replace(/[\\/"]/g,' '))+'.m3u?link='+t.hash+'&amp;m3u">'+L.playlist+'</a>':'')+(S.seen.length&&pl.length>1?'<a class="b" href="/playlist?hash='+t.hash+'&amp;fromlast">'+L.fromlast+'</a>':'')+
(all.length&&S.dl&&!dlof(t.hash)?b('dlall',L.dlall):'')+b('test',L.test)+b('magnet','Magnet')+b('ren',L.edit)+'<span data-live>'+b('shut',L.close)+'</span>'+b('del',S.sure==='del'?L.sure:L.del,'d')+'</div>'+delbox(t.hash)+tested(t.hash)+(dlof(t.hash)?'<p class="row"><span class="dim'+(dlof(t.hash).error?' err':'')+'" data-dl="'+t.hash+'">'+esc(dlword(dlof(t.hash)))+'</span>'+b('dlgo:'+t.hash,L.dlt)+'</p>':'')+
(S.ren?'<form id="ren"><div class="row"><input id="name" class="g" value="'+esc(t.title)+'" placeholder="'+L.name+'" aria-label="'+L.name+'"><select id="tcat" class="g" aria-label="'+L.category+'">'+opts(cats(L.nocat,t.category),t.category||'')+'</select></div><div class="row"><input id="poster" class="g" value="'+esc(t.poster)+'" placeholder="'+L.poster+'" aria-label="'+L.poster+'"><button class="p">'+L.save+'</button></div>'+(mod('tmdb')?'<div id="pkr"></div>':'')+'</form>':'')+
'<div class="row"><h2>'+L.files+'</h2>'+hb('files')+(ss.length>1&&!S.allf?'<select id="season" class="g" aria-label="'+L.season+'">'+opts(ss.map(function(n){return [String(n),L.season+' '+n]}),String(s))+'</select>':'')+(pl.length?'<label class="row dim"><input type="checkbox" id="allf"'+(S.allf?' checked':'')+'>'+L.allfiles+'</label>':'')+(S.seen.length?b('unsee',S.sure==='unsee'?L.unseesure:L.unsee,'z'):'')+'</div>'+ht('files',L.fileh)+
(l.length?l.map(function(f,i){var d=dir(f);return (S.allf&&d!==(i?dir(l[i-1]):'')?'<h3>'+esc(d||'/')+'</h3>':'')+file(t,f)}).join(''):'<p class="h">'+(busy?L.getting:L.nofiles)+'</p>')}

/* настройки */
function text(k){return L.s[k]||[k.split('.')[1]||k,'']}
/* эти строки общий сброс не трогает: иначе можно потерять доступ */
var KEEP={'server.port':1,'server.listen':1,'server.allow':1,'server.names':1,'network.proxy':1};
function items(){return (S.conf||{}).items||[]}
function byKey(k){return items().filter(function(i){return i.key===k})[0]}
function put1(k,v){var it=byKey(k);if(chosen(it)||usual(it)===it.default?v===it.value:v===usual(it))delete S.edit[k];else S.edit[k]=v;delete S.bad[k];S.ask=null}
/* 50% предзагрузки в файле — свой выбор, обычная действует, пока строки нет: сброс шлёт пустое */
/* У этих строк «не задано» и то же число, вписанное руками, — разное. */
var OWN={'cache.preload':1,'cache.next_episode':1};
function usual(it){return OWN[it.key]?'':it.default}
function chosen(it){return it.value!==it.default||OWN[it.key]&&it.source!=='default'}
function far(it){var e=S.edit[it.key];return e===undefined?chosen(it):e!==usual(it)}
function said(it,v){return v===it.value&&chosen(it)?val(v):v||usual(it)===it.default?val(v||it.default):L.def.toLowerCase()}
function odd(it){return it.edit&&!KEEP[it.key]&&far(it)}
function oddMod(m){if(m.id==='password'||m.state==='unavailable')return null;var s={},n=0,o={id:m.id};(m.settings||[]).forEach(function(x){if(x.changed&&x.type!=='secret'&&x.edit!==false&&x.key!=='allow'){s[x.key]=null;n++}});if(n)o.settings=s;if(m.source!=='flag'&&m.enabled!==m.default){o.enabled=m.default;n++}return n?o:null}
function reset(g){items().forEach(function(it){if((g==='all'||it.key.split('.')[0]===g)&&odd(it))put1(it.key,usual(it))});
if(g==='all'||g==='modules'){S.mres=S.mods.map(oddMod).filter(Boolean)}S.kept=true;if(!Object.keys(S.edit).length&&!S.mres.length)msg(L.nochange);draw()}
function val(v){return v===''||v==null?L.unset:show(v).replace(/\n/g,'; ')}
function was(n,a,z){return '<li>'+esc(n)+': '+esc(a)+' → <b>'+esc(z)+'</b></li>'}
function boots(){return items().filter(function(i){return i.waiting})}
function show(v){return L.o[v]?L.o[v]+' ('+v+')':v==='yes'?L.yes:v==='no'?L.no:v===''?L.unset:v}
/* предзагрузка: число и выбор «МБ или %». Другую запись (формулу) показываем как есть, обычным полем */
var PRE='cache.preload';
function prebytes(v){var m=/^(\d+(?:\.\d+)?) *([KMGT\u041a\u041c\u0413\u0422])[B\u0411]$/i.exec(v||'');return m?m[1]*Math.pow(1024,'KMGT\u041a\u041c\u0413\u0422'.indexOf(m[2].toUpperCase())%4+1):null}
function prepart(v){var m=/^(\d+(?:\.\d+)?) *%$/.exec(v),n=prebytes(v);return m?{n:+m[1],u:'%'}:n!==null?{n:+(n/1048576).toFixed(2),u:'MB'}:v?null:{n:'',u:S.preu||'MB'}}
function preput(n,u){return n+(u==='%'?'%':' MB')}
function preval(){var it=byKey(PRE),e=S.edit[PRE];return e!==undefined?e:chosen(it)?it.value:''}
function precache(){var e=S.edit['cache.size'];return prebytes(e||(byKey('cache.size')||{}).value)}
/* набранное и ещё не сохранённое число при смене единицы остаётся числом, сохранённое пересчитывается */
function preswap(u){var v=preval(),p=prepart(v),c=precache(),n=v,o=S.preb;if(p&&p.n!==''&&p.u!==u){
if(S.edit[PRE]!==undefined&&S.pret===v&&(u!=='%'||p.n<=100))S.pret=n=preput(p.n,u);
else if(o&&o[1]===v&&o[2]===c)n=o[0];
else if(!p.n)n=preput(0,u);
else if(!c){msg(L.precalc,true);return draw()}
else n=u==='%'?preput(Math.min(100,Math.max(.01,+(p.n*1048576/c*100).toFixed(2))),u):preput(Math.max(1,Math.round(p.n/100*c/1048576)),u);
S.preb=[v,n,c];put1(PRE,n)}S.preu=u;draw()}
/* выбор единицы открывают мышью или пальцем: перерисовка в этот миг закрыла бы список */
var PREO=false;
document.addEventListener('mousedown',function(e){PREO=e.target.id==='preu'},true);
document.addEventListener('keydown',function(){PREO=false},true);
function prefield(p,a,bad){return '<span class="two"><input'+a+' class="'+(bad?'bad':'')+'" value="'+p.n+'" placeholder="'+L.preusual+'" inputmode="decimal" autocomplete="off"><select id="preu" aria-label="'+L.preunit+'">'+opts([['MB',L.units[2]],['%','%']],p.u)+'</select></span>'}
function prenote(){var p=prepart(preval()),c=precache();return !p||!p.n||!c?'':p.u==='%'?p.n>100?'':'≈ '+size(c*p.n/100):p.n*1048576>c?L.precap:''}
function item(it){var t=text(it.key),k=it.key,p=k.split('.'),e=S.edit[k],v=e===undefined?it.value:e,bad=S.bad[k],pre=k===PRE&&prepart(preval()),usl=k===PRE?L.preusual:val(it.default),a=' data-o="'+esc(k)+'" id="o-'+esc(k.replace(/[^a-z0-9]/gi,'-'))+'" aria-label="'+esc(t[0])+'"',c;
if(!it.edit)c='<span class="v">'+esc(show(it.value))+'</span>';
else if(it.type==='bool')c='<input type="checkbox"'+a+(v==='yes'?' checked':'')+'>';
else if(it.type==='choice')c='<select'+a+'>'+opts(it.options.map(function(o){return [o,show(o)]}),v)+'</select>';
else if(it.type==='lines')c='<textarea'+a+' rows="'+Math.max(2,v.split('\n').length)+'" class="'+(bad?'bad':'')+'" placeholder="'+L.unset+'" autocapitalize="off" spellcheck="false">'+esc(v)+'</textarea>';
else if(pre)c=prefield(pre,a,bad);
else c='<input'+a+' class="'+(bad?'bad':'')+'" value="'+esc(v)+'" placeholder="'+(usual(it)===it.default?L.unset:esc(it.default))+'" autocapitalize="off" autocomplete="off">';
return '<div class="s'+(it.type==='bool'&&it.edit?'':' x')+'"><div>'+esc(t[0])+(it.source==='flag'?'<em>'+L.fromflag+'</em>':it.source==='app'?'<em>'+L.fromapp+'</em>':'')+(it.waiting?'<em>'+L.boot+'</em>':'')+(k===PRE&&prenote()?'<em>'+esc(prenote())+'</em>':'')+'</div>'+hb(k)+c+(bad?'<p class="h err">'+esc(bad.indexOf(L.mistake)===0||bad.indexOf(LANG.en.mistake)===0?bad+'.':L.badval+(it.default?' '+L.eg+' '+it.default+'.':'')+' '+bad[0].toUpperCase()+bad.slice(1)+'.')+'</p>':'')+
(it.edit&&far(it)?b('def:'+k,L.back+': '+esc(usl),'z'):'')+
ht(k,t[1]+' '+(it.source==='flag'?L.flagh+' ':it.source==='app'?L.apph+' ':'')+(it.edit&&it.apply==='restart'?L.booth+' ':'')+L.def+': '+usl+'. '+L.infile+': '+(k==='speed.vars'?'[vars]':k==='speed.rules'?'[speed] until, then':'['+p[0]+'] '+p.slice(1).join('.')))+'</div>'}
function mrow(m){var t=L.m[m.id]||[m.title||m.id,''],k='m.'+m.id,tag=m.state==='failed'||m.state==='unavailable'?'<em class="d">'+L[m.state]+'</em>':m.restart_required?'<em>'+L.boot+'</em>':m.source==='flag'?'<em>'+L.fromflag+'</em>':m.source==='app'?'<em>'+L.fromapp+'</em>':'';
return '<div class="s"><div>'+esc(t[0])+tag+'</div>'+hb(k)+'<input type="checkbox" id="m-'+esc(m.id)+'" data-m="'+esc(m.id)+'" aria-label="'+esc(t[0])+'"'+(m.enabled?' checked':'')+(m.source==='flag'||m.state==='unavailable'||S.busy===k?' disabled':'')+'>'+(m.error?'<p class="h err">'+esc(m.error)+'</p>':'')+(S.sure==='web'&&m.id==='web'?'<p class="h err">'+L.webask+' '+b('weboff',L.turnoff,'d')+'</p>':'')+
ht(k,t[1]+' '+(m.source==='flag'?L.flagh+' ':'')+L.infile+': [modules] '+m.id)+'</div>'+
(m.state!=='unavailable'&&m.settings&&m.settings.length?'<div class="sub">'+m.settings.map(function(s){return mset(m,s)}).join('')+(m.id==='https'?cert():m.id==='search_torznab'&&m.enabled?tzs():m.id==='sitefilter'&&m.enabled?wafs():'')+'</div>':'')}
/* серверы поиска, как в настройках TorrServer: список лежит в /settings, там же его правят приложения */
function tzs(){var f=S.tzf,ro=(S.conf||{}).read_only,i=function(k,n,x){return '<input id="tz'+k+'" class="g" data-z="'+k+'" value="'+esc(f[k])+'" placeholder="'+n+'" aria-label="'+n+'" autocapitalize="off" autocomplete="off" spellcheck="false"'+(x||'')+'>'},
st=function(k){return S.tzr[k]?'<p class="h" role="status">'+esc(S.tzr[k])+'</p>':''};
return '<div class="s x"><div>'+L.tz+'</div>'+hb('tz')+ht('tz',L.tzh)+'</div>'+S.tz.concat(own()?[{Host:own(),own:1}]:[]).map(function(t,n){return '<div class="f"><span class="n">'+esc(t.Name||hname(t.Host))+' <span class="dim">'+(t.own?L.tzown:esc((t.Name?hname(t.Host)+', ':'')+(t.CatType==='all'?L.tzall:t.CatType==='manual'?t.Categories||L.tzall:L.tzusual)))+'</span></span><span class="a">'+b('tztest:'+n,L.test)+(t.own||ro?'':b('tzdel:'+n,S.sure==='tzdel'+n?L.sure:L.del,'d'))+'</span>'+st(n)+'</div>'}).join('')+
(ro?'':'<form id="tz"><div class="row">'+i('n',L.name)+i('h',L.tzhost)+i('k',L.tzkey,' type="password"').replace('autocomplete="off"','autocomplete="new-password"')+i('c',L.tzcat)+'</div><div class="row">'+b('tztest:new',L.test)+'<button class="p">'+L.tzadd+'</button></div>'+st('new')+'</form>')}
function tzload(){return api('/settings',{action:'get'}).then(function(d){S.tz=(d&&d.TorznabUrls||[]).map(function(t){t=t||{};return {Name:t.Name,Host:t.Host,CatType:t.CatType,Categories:t.Categories}})},function(){S.tz=[]})}
/* список перечитываем перед самой правкой: его могло поменять приложение; и после — принял ли сервер */
function tzput(change,done){if(S.busy==='tz')return;S.busy='tz';return api('/settings',{action:'get'}).then(function(d){var l=change((d.TorznabUrls||[]).slice());if(!l)throw new Error(L.tzold);d.TorznabUrls=l;return api('/settings',{action:'set',sets:d}).then(tzload).then(function(){if(S.tz.length!==l.length)throw new Error(L.ro);S.tzr={};S.src='';if(done)S.tzf={};msg(L.saved)})}).catch(function(e){fail(e);return tzload()}).then(function(){S.busy='';draw()})}
function tzok(){var f=S.tzf;if((f.h||'').trim()&&(f.k||'').trim())return true;S.tzr['new']=L.tzneed;draw()}
/* кого пускать по адресу и какие сайты запретить: списки TorrServer, раздел waf */
function wafs(){var w=S.waf;if(!w)return '';if((w.warnings||[]).some(function(x){return x.list==='storage'}))return '<p class="h err">'+L.wafread+'</p>';return ['whitelist','blacklist','referers'].map(function(k){var t=L.waf[k],v=S.wafe[k]===undefined?w[k]||'':S.wafe[k];return '<div class="s x"><div>'+t[0]+'</div>'+hb('waf.'+k)+'<textarea data-w="'+k+'" id="waf-'+k+'" rows="'+Math.max(1,Math.min(12,v.split('\n').length))+'" aria-label="'+t[0]+'" placeholder="'+L.unset+'" autocapitalize="off" spellcheck="false"'+(w.read_only?' disabled':'')+'>'+esc(v)+'</textarea>'+
(w.warnings||[]).filter(function(x){return x.list===k}).map(function(x){return '<p class="h err">'+L.wafbad.replace('{line}',+x.line||'?')+'</p>'}).join('')+ht('waf.'+k,t[1])+'</div>'}).join('')+'<div class="row" id="wafrow"'+(Object.keys(S.wafe).length?'':' hidden')+'>'+(S.sure==='wafsave'?'<p class="err">'+L.wafask+'</p>':'')+b('wafsave',S.sure==='wafsave'?L.anyway:L.save,'p')+b('wafno',L.cancel)+'</div>'}
function cert(){var s=S.ssl,c=s&&s.cert,own=c&&c.source==='self-signed',k='https.now';if(!c||!mod('https'))return '';
return '<div class="s x"><div>'+L.cert+'</div>'+hb(k)+'<span class="v">'+(own?L.certown:L.certyour)+(c.not_after?', '+L.till+' '+new Date(c.not_after).toLocaleDateString():'')+'</span><p class="h">'+esc([(c.dns_names||[]).concat(c.ips||[]).join(', ')&&L.certfor+' '+(c.dns_names||[]).concat(c.ips||[]).join(', '),!own&&c.issuer&&L.certby+' '+c.issuer,!own&&c.cert_file&&L.certfile+' '+c.cert_file].filter(Boolean).join('. '))+'</p>'+(c.error?'<p class="h err">'+esc(c.error)+'</p>':'')+
'<div class="row"><a class="b" href="https://'+esc(location.hostname+':'+s.port)+'/">'+L.certopen+'</a><a class="b" href="/ssl/cert">'+L.certget+'</a>'+(s.cert_from_flags||s.read_only?'':b('ssl:file',L.certput)+(own?b('ssl:regenerate',S.sure==='ssl'?L.certsure:L.certnew):b('ssl:selfsigned',L.certback)))+'</div>'+ht(k,L.certh)+'</div>'}
function mset(m,s){var k=m.id+'.'+s.key,t=text(k),a=' data-ms="'+esc(m.id)+'" data-k="'+esc(s.key)+'" data-t="'+esc(s.type)+'" id="ms-'+esc(k.replace(/[^a-z0-9]/gi,'-'))+'" aria-label="'+esc(t[0])+'"',ro=s.edit===false?' disabled':'';
return '<div class="s'+(s.type==='bool'?'':' x')+'"><div>'+esc(t[0])+'</div>'+hb(k)+(s.type==='bool'?'<input type="checkbox"'+a+ro+(s.value?' checked':'')+'>':'<input'+a+ro+(s.type==='secret'?' type="password" autocomplete="new-password" placeholder="'+(s.set?L.isset:L.unset)+'"':s.type==='int'?' inputmode="numeric" value="'+esc(s.value)+'"':' value="'+esc([].concat(s.value==null?'':s.value).join(', '))+'" placeholder="'+L.unset+'"')+'>')+(s.changed&&s.type!=='secret'&&!ro?b('mdef:'+k,L.back,'z'):'')+ht(k,t[1]+' '+L.infile+': ['+m.id+'] '+s.key)+'</div>'}
/* итог кнопки «Проверить»: слова здесь, коды и числа — от сервера */
function checks(){if(!S.chk)return '';if(S.chk===1)return '<p class="h" role="status">'+L.checking+'</p>';
return '<div role="status">'+S.chk.map(function(c){var f=c.facts||{},t=(L.chk[c.code]||c.code)+(c.code==='router_open'&&f.outer!==f.port?' '+L.chk.router_outer:'');
return '<div class="ck '+esc(c.state)+'"><b>'+esc(L.chkn[c.id]||c.id)+'</b> <em>'+esc(L['chk'+c.state])+'</em><p>'+esc(t.replace(/\{(\w+)\}/g,function(m,k){return /^(free|need|size)$/.test(k)?size(f[k])||'0':f[k]}))+'</p></div>'}).join('')+'</div>'}
/* обновление: d — ответ /update, слова выбираем по d.how и d.state */
function updbox(){var d=S.upd;if(!d)return '';if(d===1)return '<p class="h" role="status">'+L.updask+'</p>';var f=function(s){return esc(s.replace(/\{(\w+)\}/g,function(m,k){return d[k]}))},self=d.how==='self',st=d.state,out='';
if(st==='loading')out='<p>'+L.updload+' '+(size(d.got)||0)+(d.all?' / '+size(d.all):'')+'</p>';
else if(st==='waiting')out='<p>'+L.updwait+'</p><div class="row">'+b('updnow',L.updnow)+'</div>';else if(st==='trying')out='<p>'+L.updtry+'</p>';
else{if(st==='failed')out='<p class="err">'+esc(d.why)+'</p>';if(d.latest)out+='<p>'+f(d.newer?L.updnew:L.updsame)+(d.newer?' <a href="'+esc(d.site+'/tag/v'+d.latest)+'" target="_blank" rel="noreferrer">'+L.updlist+'</a>':'')+'</p>';
if(d.latest&&d.newer)out+=self?'<div class="row">'+b('updgo',S.sure==='updgo'?L.updsure:L.updgo.replace('{latest}',esc(d.latest)),'p')+'</div>':'<p>'+f(L.updhow[d.how])+'</p>'+(L.updcmd[d.how]?'<pre>'+f(L.updcmd[d.how])+'</pre>':'')}
return '<div class="box" role="status">'+out+'</div>'}
/* пока сервер меняет себя, он то молчит, то отвечает; закончил — отвечает новым номером */
function updpoll(){var n=0,to=S.upd.latest;clearTimeout(timer);S.busy='restart';(function look(){setTimeout(function(){api('/update').then(function(d){n=0;
if(d.version===to&&d.state==='idle'){location.reload();return}d.latest=to;d.newer=true;S.upd=d;if(/^(failed|idle)$/.test(d.state)){S.busy='';draw();poll();return}draw();look()},function(){if(++n<150)look();else{S.busy='';msg(L.nostart,true);poll()}})},1000)})()}
function groups(){var h='',q=S.q.trim(),g={},order=[];
h+=sec('modules',L.modules,S.mods.filter(function(m){return !q||hit(m.id,L.m[m.id]||m.title||'')}).map(mrow).join('')+(!q&&S.mods.some(oddMod)?b('reset:modules',L.resetb,'z'):''),q||S.grp.modules);
((S.conf||{}).items||[]).forEach(function(it){var s=it.key.split('.')[0];if(!g[s]){g[s]=[];order.push(s)}if(!q||hit(it.key,L.g[s]||'',text(it.key)))g[s].push(it)});
order.forEach(function(s){h+=sec(s,L.g[s]||s,g[s].map(item).join('')+(!q&&g[s].some(odd)?b('reset:'+s,L.resetb,'z'):''),q||S.grp[s])});
var pr=function(k,n,hint,c,x){return !q||hit(n,hint,L.page)?'<div class="s'+(x?' x':'')+'"><div>'+n+'</div>'+hb('p.'+k)+c+ht('p.'+k,hint)+'</div>':''};
h+=sec('page',L.page,pr('lang',L.lang,L.langh,'<select id="lang" aria-label="'+L.lang+'">'+opts([['ru',LANG.ru._],['en',LANG.en._]].concat(S.langs.filter(function(l){return l.code!=='ru'&&l.code!=='en'}).map(function(l){return [l.code,l.name]})),LS.lang)+'</select>',1)+
pr('dark',L.theme,L.local,'<select id="dark" aria-label="'+L.theme+'">'+opts([['',L.light],['dark',L.dark],['auto',L.auto]],LS.theme)+'</select>',1)+
pr('posters',L.posters,L.postersh+' '+L.local,'<input type="checkbox" id="posters" aria-label="'+L.posters+'"'+(LS.posters?' checked':'')+'>')+
pr('player',L.player,L.playerh+' '+L.local,'<select id="pl" aria-label="'+L.player+'">'+opts([['',L.no]].concat(Object.keys(PLAYERS).map(function(k){return [k,k==='android'?L.app:PLAYERS[k]]})),LS.player)+'</select>',1),q||S.grp.page);
h+=sec('check',L.checkt,!q||hit(L.checkt,L.check)?'<div class="s x"><div>'+L.checkt+'</div>'+hb('p.check')+b('check',L.check,'k')+ht('p.check',L.checkh)+'</div>'+checks():'',q||S.grp.check||S.chk);
h+=sec('update',L.updt,!q||hit(L.updt,L.updcheck)?'<div class="s x"><div>TorrBoost '+esc((S.upd||{}).version||S.ver)+'</div>'+hb('p.upd')+b('upd',L.updcheck,'k',S.busy==='restart'?' disabled':'')+ht('p.upd',L.updh)+'</div>'+updbox():'',q||S.grp.update||S.upd);
h+=sec('test',L.speedt,!q||hit(L.speedt,L.net)?'<div class="s x"><div>'+L.net+(S.net?'<em>'+S.net+'</em>':'')+'</div>'+hb('p.net')+b('net',L.test,'k')+ht('p.net',L.neth)+'</div>':'',q||S.grp.test);
h+=sec('danger',L.danger,!q||hit(L.stop,L.wipe,L.danger,L.reset)?'<div class="s x"><div>'+L.reset+'</div>'+hb('p.reset')+b('reset:all',L.reset,'k')+ht('p.reset',L.reseth+' '+L.kept)+'</div><div class="s x"><div>'+L.wipe+'</div>'+hb('p.wipe')+b('wipe',S.sure==='wipe'?L.sure:S.wiping?L.wiping:L.wipe,'d k',S.wiping?' disabled':'')+ht('p.wipe',L.wipeh)+'</div>'+wipebox()+'<div class="s x"><div>'+L.stop+'</div>'+hb('p.stop')+b('stop',S.sure==='stop'?L.sure:L.stop,'d k')+ht('p.stop',L.stoph)+'</div>':'',q||S.grp.danger);
return h||'<p class="h">'+L.none+'</p>'}
function settings(){var c=S.conf||{},p=c.problems||[],w=boots(),u=c.undo||[];return '<div class="row"><input id="q" type="search" class="g" value="'+esc(S.q)+'" placeholder="'+L.filters+'" aria-label="'+L.filters+'"><label class="row dim"><input type="checkbox" id="hints"'+(S.hints?' checked':'')+'>'+L.hints+'</label></div>'+(p.length?'<div class="h err">'+L.problems+'<br>'+p.map(esc).join('<br>')+'</div>':'')+(c.read_only?'<p class="h">'+L.ro+'</p>':'')+
(w.length||c.engine_waiting?'<div class="box"><p>'+(w.length?L.needboot+' '+esc(w.map(function(i){return text(i.key)[0]}).join(', '))+'.':L.engwait)+(c.can_restart?'':' '+L.bootself)+'</p>'+(c.can_restart?b('restart',S.sure==='restart'?L.bootsure:L.restart,'p'):'')+'</div>':'')+
(u.length&&!c.read_only?S.sure==='revert'?'<div class="box"><p>'+L.reverth+'</p><ul>'+u.map(function(x){var s=x.key.split('.')[0];return was(L.s[x.key]?text(x.key)[0]:s==='modules'?(L.m[x.key.slice(8)]||[x.key])[0]:x.key,x.now||x.then?val(x.now||L.def):'…',x.now||x.then?val(x.then||L.def):'…')}).join('')+'</ul>'+b('revert',L.revertyes,'p')+' '+b('norevert',L.cancel)+'</div>':'<div class="row">'+b('revert',L.revert)+'</div>':'')+'<div id="out">'+groups()+'</div>'+(S.ver?'<p class="h">TorrBoost '+esc(S.ver)+'</p>':'')}

/* инструкции: тот же текст, что на GitHub и в /manual.md. Глава — «##», показываем по одной; якоря, как на GitHub */
var MAN={};
function mlang(){return LS.lang==='ru'?'ru':'en'}
function slug(s){return s.toLowerCase().replace(/[^a-z\u0430-\u044f\u04510-9 _-]/g,'').replace(/ /g,'-')}
function inl(s){var c=[];return esc(s).replace(/`([^`]+)`/g,function(_,x){return '\u0001'+(c.push(x)-1)+'\u0001'}).replace(/\*\*(.+?)\*\*/g,'<b>$1</b>').replace(/\[([^\]]+)\]\(([^)\s]+)\)/g,function(_,t,u){
return u.charAt(0)==='#'?'<a href="#manual/'+u.slice(1)+'">'+t+'</a>':'<a href="'+(/^https?:/.test(u)?u+'" target="_blank" rel="noreferrer':'/'+u)+'">'+t+'</a>'}).replace(/\u0001(\d+)\u0001/g,function(_,i){return '<code>'+c[i]+'</code>'})}
function man(md){var out=[],s=null,ids={},l=md.split('\n'),i=0,x,m,p,row=function(r,t){return '<tr>'+r.replace(/^\||\|\s*$/g,'').split('|').map(function(c){return '<'+t+'>'+inl(c.trim())+'</'+t+'>'}).join('')+'</tr>'},
take=function(re){for(p=[];i<l.length&&re.test(l[i]);i++)p.push(l[i]);s.x+=' '+p.join(' ')};
while(i<l.length){x=l[i];if(m=/^(#{2,4}) (.+)$/.exec(x)){p=slug(m[2]);if(ids[p]!==undefined)p+='-'+(++ids[p]);else ids[p]=0;s={n:m[1].length,t:m[2],id:p,h:'',x:''};if(s.n===2)out.push([]);out[out.length-1].push(s);i++}
else if(!s||!x.trim())i++;
else if(/^```/.test(x)){i++;take(/^(?!```)/);i++;s.h+='<pre>'+esc(p.join('\n'))+'</pre>'}
else if(/^\|/.test(x)){take(/^\|/);s.h+='<div class="tw"><table>'+row(p[0],'th')+p.slice(2).map(function(r){return row(r,'td')}).join('')+'</table></div>'}
else if(m=/^(- |\d+\. )/.exec(x)){take(/^(- |\d+\. )/);m=m[1]==='- '?'ul':'ol';s.h+='<'+m+'>'+p.map(function(r){return '<li>'+inl(r.replace(/^(- |\d+\. )/,''))+'</li>'}).join('')+'</'+m+'>'}
else{take(/^[^#|\s]/);if(!p.length){i++;continue}s.h+='<p>'+inl(p.join(' '))+'</p>'}}return out}
function mload(){var g=mlang();if(MAN[g])return;delete MAN[g];fetch('/manual'+(g==='ru'?'.ru':'')+'.md').then(function(r){if(!r.ok)throw 0;return r.text()}).then(function(t){MAN[g]=man(t)}).catch(function(){MAN[g]=null}).then(function(){if(S.man!==null){draw();mgo()}})}
function mgo(){var e=S.man&&document.getElementById('m-'+S.man);if(e)e.scrollIntoView();else window.scrollTo(0,0)}
function plain(s){return s.replace(/[`*|]|\]\([^)]*\)/g,' ').replace(/\[(?=[^\]]*$)/g,'').replace(/\s+/g,' ')}
function mrows(){var d=MAN[mlang()],w=S.mq.toLowerCase().split(/\s+/).filter(Boolean),r=[],c=d&&mchap(d);if(!d)return '<p class="h">'+(d===null?L.offline:L.loading)+'</p>';
var a=function(s,x,on){return '<a class="t" href="#manual/'+s.id+'"'+(on?' aria-current="true"':'')+'><span class="n">'+inl(s.t)+x+'</span></a>'};
if(!w.length)return d.map(function(k){return a(k[0],'',S.man&&k===c)}).join('');
d.forEach(function(k){k.forEach(function(s){var t=s.t.toLowerCase(),x=(t+' '+s.x).toLowerCase();if(w.every(function(q){return x.indexOf(q)>=0}))r.push([w.every(function(q){return t.indexOf(q)>=0})?0:1,r.length,s])})});
return r.sort(function(p,q){return p[0]-q[0]||p[1]-q[1]}).slice(0,50).map(function(q){var x=plain(q[2].x),i=Math.max(0,x.toLowerCase().indexOf(w[0])-40);return a(q[2],'<br><span class="dim">'+esc((i?'…':'')+x.substr(i,140))+'</span>')}).join('')||'<p class="h">'+L.none+'</p>'}
function mchap(d){return d.filter(function(k){return k.some(function(s){return s.id===S.man})})[0]||d[0]}
function toc(){return '<input id="mq" type="search" value="'+esc(S.mq)+'" placeholder="'+L.manq+'" aria-label="'+L.manq+'"><nav id="toc">'+mrows()+'</nav><p class="h">'+L.manai+' <a href="/llms.txt">'+esc(location.origin)+'/llms.txt</a></p>'+b('mai',L.copy)}
function chapter(){var d=MAN[mlang()],c=d&&mchap(d),n=d&&d[d.indexOf(c)+1],p;if(!d)return mrows();p=c.filter(function(s){return s.n===3});
return '<article class="md">'+c.map(function(s,i){var h='h'+(s.n-1);return '<'+h+' id="m-'+s.id+'">'+inl(s.t)+'</'+h+'>'+s.h+(!i&&p.length>2?'<p class="mt">'+p.map(function(s){return '<a href="#manual/'+s.id+'">'+inl(s.t)+'</a>'}).join('')+'</p>':'')}).join('')+(n?'<p><a class="b" href="#manual/'+n[0].id+'">'+inl(n[0].t)+' ›</a></p>':'')+'</article>'}

/* отрисовка: целиком по действию, раз в секунду — только цифры */
/* Страницу могут перерисовать, пока человек печатает. Браузер при этом сам шлёт change (DR его глушит) или молча теряет набранное:
   возвращаем текст в поле, а если его больше не трогали, change шлём сами, когда из поля уйдут. */
var DR=false;
function draw(){var e=document.activeElement,raw=e&&/^(text|password|number|textarea)$/.test(e.type)&&(e.getAttribute('data-o')||e.getAttribute('data-ms'))&&e.value!==e.defaultValue?e.value:null,sel=e&&e.id?'#'+e.id:e&&e.getAttribute&&e.getAttribute('data-a')?'button[data-a="'+e.getAttribute('data-a')+'"]':'',from,lk=$('#link')&&$('#link').value,nm=S.ren&&$('#name')?[$('#name').value,$('#poster').value,$('#tcat').value]:null,lt=$('.l')&&$('.l').scrollTop,t=cur();
try{from=e.selectionStart}catch(x){}
document.documentElement.lang=LS.lang;document.documentElement.className=LS.theme==='dark'||LS.theme==='auto'&&SYS&&SYS.matches?'dark':'';
var ls=$('.ls')&&$('.ls').scrollTop,nf=$('.nf')&&$('.nf').scrollTop;
var html='<div class="w'+(S.page?' dlp':'')+(S.set||S.open||S.man?' sel':'')+'"><header>'+b('back','‹ '+(S.page?L.dlt:S.man?L.man:L.torrents),'bk')+'<b>TorrBoost</b>'+[['home',L.torrents,!S.set&&!S.page&&S.man===null],['dlpage',L.dlt,S.page],['set',L.settings,S.set],['man',L.man,S.man!==null]].map(function(t){return b(t[0],t[1],'tab',t[2]?' aria-current="page"':'')}).join('')+'<span class="st" id="st"></span></header>'+offer()+(S.page?dlpage()+'</div>':'<div class="cols"><div class="l">'+(S.man!==null?toc():addForm()+filterBar()+'<div id="rows">'+rows()+'</div>')+'</div><div class="c">'+(S.set?settings():S.man!==null?chapter():t?detail(t):'<p class="dim">'+(S.open&&!S.list?L.loading:L.empty)+'</p>')+'</div></div></div>');DR=true;try{app.innerHTML=html}finally{DR=false}if(S.page){dlpaint();if(ls)$('.ls').scrollTop=ls;if(nf&&$('.nf'))$('.nf').scrollTop=nf}
if(lk)$('#link').value=lk;if(nm&&$('#name')){$('#name').value=nm[0];$('#poster').value=nm[1];$('#tcat').value=nm[2]}
pks('a');pks('r');
if(lt)$('.l').scrollTop=lt;
if(sel){try{var n=document.querySelector(sel);if(n){if(raw!==null&&n.value!==raw){n.value=raw;n._raw=raw}n.focus({preventScroll:true});if(from!=null&&n.setSelectionRange)n.setSelectionRange(from,from)}}catch(x){}}
panel();
nums();paint()}
/* нижняя панель: что изменится, предупреждение или строки для закрытого файла */
function panel(){var ks=Object.keys(S.edit),n=ks.length+S.mres.length,h='',eng=false,rst=false;
if(S.lines)h='<p>'+L.locked+'</p><pre>'+esc(S.lines)+'</pre><div class="row">'+b('cplines',L.copy,'p')+b('nolines',L.close)+'</div>';
else if(S.ask)h='<p class="err">'+S.ask.confirm.map(function(k){return L.danger1[k]||''}).join(' ')+(S.ask.cut?' <b>'+L.cut+'</b>':'')+'</p><div class="row">'+b(S.ask.undo?'revert':'save',L.anyway,'d')+b('undo',L.cancel)+'</div>';
else if(n){h='<ul>'+ks.map(function(k){var it=byKey(k);eng=eng||it.apply==='engine';rst=rst||it.apply==='restart';return was(text(k)[0],said(it,chosen(it)?it.value:''),said(it,S.edit[k]||''))}).join('')+
S.mres.map(function(o){var m=S.mods.filter(function(x){return x.id===o.id})[0],t=(L.m[o.id]||[o.id])[0];return (o.enabled===undefined?'':was(t,m.enabled?L.yes:L.no,o.enabled?L.yes:L.no))+Object.keys(o.settings||{}).map(function(k){return was(t+', '+text(o.id+'.'+k)[0],'…',L.def.toLowerCase())}).join('')}).join('')+'</ul>'+
(S.kept?'<p class="dim">'+L.kept+'</p>':'')+(eng?'<p class="dim">'+L.saveh+'</p>':'')+(rst?'<p class="dim">'+L.booth+'</p>':'')+'<div class="row">'+b('save',(S.busy==='save'?L.saving:L.save+' ('+n+')'),'p',S.busy==='save'?' disabled':'')+b('undo',L.cancel)+'</div>'}
bar.hidden=!h;bar.innerHTML=h}
function put(e,s){if(e&&e.textContent!==s)e.textContent=s}
function nums(){var h=S.off?L.offline:'<span>'+rate(S.down)+'</span>'+(S.mem?'<span class="mem">, '+L.mem+' '+size(S.mem)+'</span>':''),st=$('#st');if(st&&st._h!==h){st._h=h;st.innerHTML=h}
[].forEach.call(document.querySelectorAll('[data-l]'),function(e){var v=S.live[e.getAttribute('data-l')];put(e,v?(v.unsaved?L.unsaved:v.stat===1?L.getting1:rate(v.down)):L.rest);e.className=v?v.unsaved?'err':'on':''});
var t=cur(),v=t&&S.live[t.hash],box=$('#live'),lost=$('#lost'),c=S.cache,s=document.querySelectorAll('[data-live]');if(lost){lost.hidden=!v||!v.unsaved;if(!lost.hidden)put(lost,L.unsavedh.replace('{why}',function(){return L['why_'+v.unsaved]||v.unsaved}))}[].forEach.call(s,function(e){e.hidden=!v});if(!box)return;
if(!v){if(box.innerHTML)box.innerHTML='';return}
if(!box.firstChild)box.innerHTML='<progress max="100" value="0" aria-label="'+L.cache+'"></progress><p class="dim"></p>';
var cap=c&&c.capacity?Math.min(100,c.filled*100/c.capacity):0;if(box.firstChild.value!==cap)box.firstChild.value=cap;
put(box.lastChild,[L.speed+' '+rate(v.down),L.peers+' '+v.peers+' / '+v.known+(v.seeds?', '+L.seeds+' '+v.seeds:'')].concat(v.up>12500?[L.upload+' '+rate(v.up)]:[]).concat(c?[L.cache+' '+(size(c.filled)||0)+' / '+size(c.capacity)]:[],c&&c.ahead?[L.ahead+' '+(c.to_end?L.toend:size(c.ahead))]:[]).join('. '))}

/* карта кэша: клетка — кусок, у большой раздачи — несколько подряд */
function paint(){var m=$('#map'),d=S.mapd,v=S.live[S.open];if(!m)return;m.hidden=!d||!v;if(m.hidden)return;
var c=m.firstChild,w=m.clientWidth,q=window.devicePixelRatio||1,cols=Math.max(1,Math.floor(w/10)),n=d.PiecesCount,k=Math.ceil(n/(cols*40)),cells=Math.ceil(n/k),h=Math.ceil(cells/cols)*10,part=[],mark=[],g=c.getContext('2d'),css=getComputedStyle(document.documentElement),col=function(x){return css.getPropertyValue(x)},i,p,x,y,full=0;
for(i in d.Pieces){p=d.Pieces[i];part[Math.floor(i/k)]=(part[Math.floor(i/k)]||0)+(p.Completed?1:Math.min(1,p.Size/p.Length))/Math.min(k,n-Math.floor(i/k)*k);full+=p.Completed?1:0}
(d.Readers||[]).forEach(function(r){for(i=Math.floor(r.Start/k);i<=Math.min(cells-1,Math.floor(r.End/k));i++)mark[i]=mark[i]||1;mark[Math.floor(r.Reader/k)]=2});
c.width=w*q;c.height=h*q;c.style.height=h+'px';g.scale(q,q);
for(i=0;i<cells;i++){x=i%cols*10;y=Math.floor(i/cols)*10;g.globalAlpha=1;g.fillStyle=col(mark[i]===2?'--red':mark[i]?'--dim':'--line');g.fillRect(x,y,8,8);if(mark[i]===2)continue;g.fillStyle=col('--bg');g.fillRect(x+1,y+1,6,6);if(part[i]){g.globalAlpha=.25+.75*Math.min(1,part[i]);g.fillStyle=col('--acc');g.fillRect(x,y,8,8)}}
put(m.lastChild,L.maph.replace('{have}',full).replace('{all}',n).replace('{size}',size(d.PiecesLength))+(k>1?' '+L.mapk.replace('{n}',k):''))}
/* у большого кэша ответ бывает в мегабайт, поэтому его спрашиваем реже */
function mapload(){var h=S.open,t=Date.now();if(!S.map||S.set||!h||!S.live[h]||t<S.mapt)return;S.mapt=t+3e4;
api('/cache',{action:'get',hash:h}).then(function(d){if(S.open!==h)return;S.mapd=d&&d.PiecesCount?d:null;S.mapt=Date.now()+(d&&d.Pieces&&Object.keys(d.Pieces).length>2000?5000:900);paint()},function(){S.mapt=0})}

/* опрос: маленький /state, полный список — только когда он изменился */
function poll(){clearTimeout(timer);if(document.hidden||S.busy==='restart')return;
api('/state?hash='+(S.set?'':S.open)).then(function(d){var was=S.off;S.off=false;S.live={};S.down=0;d.torrents.forEach(function(t){S.live[t.hash]=t;S.down+=t.down});S.cache=d.cache||null;S.mem=d.mem;mapload();
if(d.rev!==rev||was||!S.list){return tor('list').then(function(l){rev=d.rev;S.list=l;if(S.page){nums();return dlpaint()}if(S.man!==null)return nums();if(!S.set)return draw();$('#rows').innerHTML=rows();nums()})}nums()},function(){if(!S.off){S.off=true;S.list?nums():draw()}})
.then(function(){if(!S.off&&Date.now()-S.dlt>(S.page||S.dl&&S.dl.list.length?1900:3e4))return dlload().then(dlinfo)}).catch(function(){}).then(function(){clearTimeout(timer);timer=setTimeout(poll,S.off?5000:S.open&&S.live[S.open]&&!S.set?1000:2000)})}
document.addEventListener('visibilitychange',function(){if(!document.hidden)poll()});
function conf(d){S.conf=d||S.conf}
function mods(){return api('/modules').then(function(d){S.mods=d.modules||[];S.offer=d.offer_password;S.ssl=S.waf=null;return Promise.all([S.set&&mod('https')&&api('/ssl/status').then(function(d){S.ssl=d},function(){}),S.set&&mod('sitefilter')&&api('/waf').then(function(d){S.waf=d},function(){}),mod('search_torznab')&&tzload()])},function(){S.mods=[];S.offer=S.pw=false;S.pp=''})}
function seen(){marks(S.open).then(function(){if(!S.page)draw()})}
/* отметки просмотра; seenh — чьи они */
function marks(h){S.seen=[];S.seenh=h;return !h||!mod('viewed')?Promise.resolve():api('/viewed',{action:'list',hash:h}).then(function(l){if(S.seenh===h)S.seen=(l||[]).map(function(x){return x.file_index})},function(){})}

/* адрес страницы: #раздача, #settings, #downloads, #downloads/раздача или #manual/глава, поэтому работает кнопка «Назад» телефона */
function route(){var h=location.hash.slice(1),wasList=!S.set&&!S.open&&!S.page&&S.man===null,wasDl=S.page,d=/^downloads(?:\/([0-9a-f]{40}))?$/.exec(h);if(wasList)scrollAt=window.pageYOffset;
S.set=h==='settings';S.page=!!d;S.man=null;if(/^manual(\/|$)/.test(h)){try{S.man=decodeURIComponent(h.slice(7))}catch(e){S.man=''}mload()}S.dsel=d&&d[1]||'';S.dfirst='';S.warn=null;if(!d&&wasDl)dlleave();S.open=/^[0-9a-f]{40}$/.test(h)?h:'';S.sure='';S.ren=false;S.cache=S.mapd=null;S.mapt=0;S.allf=false;S.wafe={};S.tzf={};S.tzr={};
if(S.set){Promise.all([fetch('/echo').then(function(r){return r.text()}).then(function(v){S.ver=v},function(){}),api('/conf').then(conf),mods(),S.upd||api('/update').then(function(d){if(d.state!=='idle'){S.upd=d;if(d.state!=='failed')updpoll()}},function(){}),api('/lang/').then(function(l){S.langs=l||[]},function(){})]).then(draw,function(e){fail(e);draw()})}else if(!d)seen();
if(d&&!wasDl){api('/conf').then(conf).then(dlpaint,function(){});S.dlt=0}
draw();if(S.man!==null)mgo();else window.scrollTo(0,S.set||S.open||S.page?0:scrollAt);poll();
var t=cur();if(t&&!files(t).length)tor('get',{hash:t.hash}).catch(function(){})}
window.addEventListener('hashchange',route);
function go(h){if(location.hash.slice(1)===h)return;if(!h)history.pushState(null,'',location.pathname);else{location.hash=h;return}route()}
window.addEventListener('popstate',function(){if(!location.hash&&(S.set||S.open||S.page||S.man!==null))route()});

/* название, постер и категория из полей под строкой добавления; many — файлов несколько, название у каждого своё */
function extra(put,many){if(!S.more)return;var n=S.an.trim(),p=S.ap.trim();if(n&&!many)put('title',n);if(p&&!many&&(PK.a.t||!mod('tmdb')))put('poster',p);if(S.ac)put('category',S.ac)}
function added(){S.more=false;S.an=S.ap=S.ac='';PK.a={l:[],n:PK.a.n+1};draw()}
/* Название фильма из имени раздачи — как у TorrServer: правила библиотеки parse-torrent-title 1.3. В строке — один признак, верно первое совпавшее правило; название кончается там, где начался самый ранний признак. */
var PTT=[[/(?!^)[([]?(?:19\d|20[012])\d[)\]]?/],[/\d{3,4}[pi]/i,/4k/i],[/EXTENDED/],[/CONVERT/],[/HC|HARDCODED/],[/(?:REAL.)?PROPER/],[/REPACK|RERIP/],[/\bRetail\b/i],[/\bRemaster(?:ed)?\b/i],[/\bunrated|uncensored\b/i],[/R\d/],[/\b(?:MKV|AVI|MP4)\b/i],
[/\b(?:HD-?)?CAM\b/,/\b(?:HD-?)?T(?:ELE)?S(?:YNC)?\b/i,/\bHD-?Rip\b/i,/\bBRRip\b/i,/\bBDRip\b/i,/\bDVDRip\b/i,/\bDVD(?:R\d)?\b/i,/\bDVDscr\b/i,/\b(?:HD-?)?TVRip\b/i,/\bTC\b/,/\bPPVRip\b/i,/\bR5\b/i,/\bVHSSCR\b/i,/\bBluray\b/i,/\bWEB-?DL\b/i,/\bWEB-?Rip\b/i,/\b(?:DL|WEB|BD|BR)MUX\b/i,/\b(?:DivX|XviD)\b/,/HDTV/i],
[/dvix|mpeg2|divx|xvid|[xh][-. ]?26[45]|avc|hevc/i],[/MD|MP3|mp3|FLAC|Atmos|DTS(?:-HD)?|TrueHD/,/Dual[- ]Audio/i,/AC-?3(?:\.5\.1)?/i,/DD5[. ]?1/i,/AAC(?:[. ]?2[. ]0)?/],[/- ?[^\-. ]+$/],
[/S\d{1,2} ?E\d{1,2}/i,/\d{1,2}x\d{1,2}/,/(?:Saison|Season)[. _-]?\d{1,2}/i],[/S\d{1,2} ?E\d{1,2}/i,/\d{1,2}x\d{1,2}/,/[ée]p(?:isode)?[. _-]?\d{1,3}/i],
[/\bRUS\b/i,/\bNL\b/,/\bFLEMISH\b/,/\bGERMAN\b/,/\bDUBBED\b/,/\b(?:ITA(?:LIAN)?|iTALiAN)\b/,/\bFR(?:ENCH)?\b/,/\bTruefrench|VF[FI]\b/i,/\bVOST(?:FR?|A)?|SUBFRENCH\b/i,/\bMULTi(?:Lang|-VF2)?\b/i]];
function ptt(s){var end=s.length;PTT.forEach(function(g){for(var i=0,m;i<g.length;i++)if((m=g[i].exec(s))){if(m.index&&m.index<end)end=m.index;break}});
s=s.slice(0,end);if(s.indexOf(' ')<0)s=s.replace(/\./g,' ');return s.replace(/_/g,' ').replace(/([(_]|- )$/,'').trim()}
/* TMDB не находит длинных названий: берём часть до скобок и черты, не больше четырёх слов */
function pshort(n){var s=n.trim(),q,i;[' [',' (',' / '].forEach(function(p){var i=s.indexOf(p);if(i>0)s=s.slice(0,i).trim()});q=ptt(s);if(q&&q.length<=65)s=q;
s=s.split(/\s+/).slice(0,4).join(' ');if(s.length>50){s=s.slice(0,50);i=s.lastIndexOf(' ');if(i>0)s=s.slice(0,i)}return s||n.trim()}
function plang(){return PL||(LS.lang==='ru'?'ru':'en')}
function pask(q){return api('/tmdb/search?query='+encodeURIComponent(pshort(q))+'&language='+plang())}
/* что искать: своё название, иначе имя раздачи; у ссылки magnet оно в dn */
function pwhat(k){var t=cur(),v,m;if(k==='a'){if(S.an.trim())return S.an.trim();m=/[?&]dn=([^&]*)/.exec($('#link').value);try{return m?ptt(decodeURIComponent(m[1].replace(/\+/g,' '))):''}catch(e){return ''}}
v=$('#name').value.trim();return v&&v!==t.title?v:ptt(t.name||'')||t.title||''}
function pset(k,u){if(k==='a')S.ap=u;var e=$(k==='a'?'#ap':'#poster');if(e)e.value=u;pks(k)}
/* первый найденный подставляем сами, пока человек не выбрал свой; all — всегда */
function pfind(k,all){clearTimeout(PK[k].pt);if(!$('#pk'+k))return;var s=PK[k],q=pwhat(k),no=++s.n,done=function(l,e){if(no!==s.n||PK[k]!==s||!$('#pk'+k))return;s.l=l;s.e=e;if(l[0]?all||!s.t:!s.t)pset(k,l[0]||'');else pks(k)};
if(!q)return done([],'');pask(q).then(function(l){done(l,l.length?'':L.pnone)},function(e){done([],e instanceof TypeError?L.offline:e.message)})}
function phand(k){var s=PK[k];s.n++;s.t=true;s.l=[];s.e='';pks(k)}
/* название или ссылка уже другие: подставленный раньше постер — не от этого фильма */
function plater(k){var s=PK[k];clearTimeout(s.pt);if(!$('#pk'+k))return;s.n++;if(k==='a'&&!s.t){s.l=[];pset(k,'')}s.pt=setTimeout(function(){pfind(k)},700)}
function pks(k){var e=$('#pk'+k),s=PK[k],f=document.activeElement,a;if(!e)return;a=f&&e.contains(f)&&f.getAttribute('data-a');
var c=(k==='a'?S.ap:$('#poster').value).trim(),web=/^https?:/i.test(c),im=function(u){return '<img alt="" src="'+esc(u)+'">'},l=s.l.map(function(u,i){return u===c?'':b('pset:'+k+i,im(u),'',' aria-label="'+L.poster+' '+(i+1)+'"')}).filter(Boolean).slice(0,12);
e.innerHTML=(web||l.length?'<div class="pk">'+(web?im(c):'')+l.join('')+'</div>':'')+'<div class="row">'+b('pfind:'+k,L.pfind)+(LS.lang==='en'?'':b('plang:'+k,plang().toUpperCase(),'',' aria-label="'+L.plang+': '+plang().toUpperCase()+'"'))+(c?b('pclr:'+k,L.pclr):'')+(s.e?'<span class="dim" role="status">'+esc(s.e)+'</span>':'')+'</div>';
if(a&&(f=e.querySelector('[data-a="'+a+'"]')))f.focus()}
/* постер уже добавленной раздаче: у файлов и найденного на трекерах полей перед глазами нет. Из имён раздачи и первого файла короткое обычно точнее */
function pfill(t,u){var a=ptt(t.title||t.name||'')||t.title,f=files(t)[0],z=f&&t.title===t.name?ptt(base(f.path)):'';if(z&&z.length<a.length)a=z;if(!a)return Promise.resolve();
return (u?Promise.resolve([u]):pask(a)).then(function(l){return l[0]&&tor('list').then(function(all){var c=all.filter(function(x){return x.hash===t.hash})[0];if(c&&!c.poster)return tor('set',{hash:c.hash,title:c.title,poster:l[0],category:c.category}).then(function(){rev='';poll()})})})}
/* новым раздачам, had — какие уже были: в них ничего не меняем. По одной; TMDB не ответил — остальных не спрашиваем */
function pfills(l,had,u){l.filter(function(t){return t&&t.hash&&!t.poster&&had.indexOf(t.hash)<0}).reduce(function(p,t){return p.then(function(){return pfill(t,u)})},Promise.resolve()).catch(function(){})}
function pauto(many){return mod('tmdb')&&S.list&&(many||!S.more||!PK.a.t)&&S.list.map(function(t){return t.hash})}
function have(u){var h=/^(?:magnet:.*[?&]xt=urn:btih:)?([0-9a-f]{40})(?:&|$)/i.exec(u);h=h&&h[1].toLowerCase();return h&&(S.list||[]).filter(function(t){return t.hash===h})[0]}
/* раздача уже в списке: ничего в ней не меняем, но сохраняем — её могло открыть приложение и только на время */
function add(o){var h=have(o.link),had=!h&&pauto(),u=S.more?S.ap:'';if(h)o={link:o.link,title:h.title};else extra(function(k,v){o[k]=v});o.save_to_db=true;return tor('add',o).then(function(t){msg(h?L.have:L.added);S.found=null;rev='';if($('#link'))$('#link').value='';added();if(t&&t.hash)go(t.hash);poll();if(had)pfills([t],had,u)},fail)}
function upload(list){var f=new FormData(),had=pauto(list.length>1);for(var i=0;i<list.length;i++)f.append('file'+i,list[i]);f.append('save','true');extra(function(k,v){f.append(k,v)},list.length>1);api('/torrent/upload',f).then(function(d){rev='';if(!d||Array.isArray(d)&&!d.length)return msg(L.badfile,true);msg(L.added);added();if(!Array.isArray(d))go(d.hash);poll();if(had)pfills([].concat(d),had)},fail)}
function find(q){var no=S.fno=(S.fno||0)+1;S.busy='find';S.found=null;draw();var e=encodeURIComponent(q),j=[];S.fmax=60;if(!srcs().some(function(x){return x[0]===S.src}))S.src='';if(mod('search_torznab')&&S.src!=='rutor')j.push('/torznab/search/?query='+e+(S.src?'&index='+S.src:''));if(mod('search_rutor')&&(!S.src||S.src==='rutor'))j.push('/search/?query='+e);
Promise.all(j.map(function(u){return api(u).catch(function(x){fail(x);return []})})).then(function(r){if(no!==S.fno)return;S.busy='';S.found=order([].concat.apply([],r.map(function(x){return x||[]})));draw()})}
function copy(s){var ok=function(){msg(L.copied)},old=function(){var a=document.createElement('textarea');a.value=s;a.style.position='fixed';a.style.opacity='0';document.body.appendChild(a);a.select();var y=false;try{y=document.execCommand('copy')}catch(e){}document.body.removeChild(a);y?ok():msg(s,true)};
if(navigator.clipboard&&window.isSecureContext)navigator.clipboard.writeText(s).then(ok,old);else old()}
function fileOf(id,t){t=t||cur();return t&&files(t).filter(function(f){return f.id===+id})[0]}
/* Просмотр. Файл, который браузер играет сам, идёт как есть; остальное — через модуль transcode, кусками (stream).
P — то, что открыто: файл, дорожки, субтитры, загрузчик. Закрыли — P уже другой, и запоздавшие ответы ничего не трогают. */
var P=null;
/* в старых телевизорах отмены запросов нет: ответ тогда просто не нужен */
function canceller(){return window.AbortController?new AbortController():null}
function wait(ms){return new Promise(function(ok){setTimeout(ok,ms)})}
/* у /gst и /subs причина отказа — простой текст */
function ask1(u,opt){opt=opt||{};opt.headers=opt.headers||{};opt.headers['X-Lang']=LS.lang;return fetch(u,opt).then(function(r){if(r.ok)return r;return r.text().then(function(t){var e=new Error(t.slice(0,200)||'HTTP '+r.status);e.status=r.status;throw e})})}
function lname(c){if(!c||c==='und')return '';try{c=new Intl.DisplayNames([LS.lang],{type:'language'}).of(c)}catch(e){}return c.charAt(0).toUpperCase()+c.slice(1)}
function aname(t,i){var c=(t.CapsName||t.Codec.split(',')[0]).replace(/^audio\/(x-)?/,''),n=t.Channels;return [lname(t.Language),t.Title,((c==='mpeg'?'':c.toUpperCase())+' '+(n===6?'5.1':n===8?'7.1':n?n+'.0':'')).trim()].filter(Boolean).join(', ')||L.track+' '+(i+1)}
function say(id,s){var e=$(id);if(!e)return;e.hidden=!s;e.innerHTML=s||''}
function vname(c){return {hvc:'HEVC (H.265)',hev:'HEVC (H.265)',dvh:'Dolby Vision',av0:'AV1',vp0:'VP9',avc:'H.264'}[c.slice(0,3)]||c}
/* модуль перекодирования: есть ли он в сборке и что с ним */
function tcode(){var m=S.mods.filter(function(m){return m.id==='transcode'})[0];return !m?'':!m.enabled?'off':m.error||m.state!=='running'?m.error||L[m.state]||m.state:'on'}

function play(id,tor){var t=tor||cur(),f=fileOf(id,t),u=link(t,f),o=outer(u,f.path),p,v,tc=VID.test(f.path)?tcode():'';if(P)stopplay();
box.innerHTML='<div class="row"><span class="n">'+esc(base(f.path))+'</span><span class="row" id="psel"></span>'+(o?'<a class="b" href="'+esc(o)+'">'+pname()+'</a>':'')+b('copy:'+id,L.link)+b('stopplay',L.close)+'</div><p id="perr" role="status" hidden></p><p id="pnote" hidden></p><video controls autoplay playsinline></video>';
box.hidden=false;v=box.querySelector('video');box.querySelector('[data-a=stopplay]').focus();
p=P={v:v,t:t,hash:t.hash,id:f.id,sid:'web'+Math.random().toString(36).slice(2,12),aud:0,auds:[],sub:'',subs:[],ends:[],got:{},beat:0,stuck:0};
v.onerror=function(){if(v.getAttribute('src'))say('#perr',L.noplay)};
v.onloadeddata=function(){say('#perr','')};
v.onplaying=function(){say('#perr','');if(p.seen||!mod('viewed'))return;p.seen=true;
/* готовый файл сервер отмечает сам, а ffmpeg читает его мимо отметок */
if(p.s)api('/viewed',{action:'set',hash:p.hash,file_index:p.id}).catch(function(){});if(S.seenh===p.hash&&S.seen.indexOf(p.id)<0){S.seen.push(p.id);if(!S.page)draw()}};
p.text=function(){subs(p)};
/* начать или, при смене дорожки, продолжить с того же места; wait — прошлый раз ещё не начался */
p.go=function(){if(!p.wait){p.at=v.currentTime;p.still=!!p.s&&v.paused}p.wait=true;if(p.s)p.s.stop();v.pause();v.autoplay=!p.still;v.defaultPlaybackRate=v.playbackRate;p.s=stream(p,p.at)};
function near(){if(P===p&&mod('subtitles')&&VID.test(f.path))ask1('/subs/'+p.hash+'/'+p.id).then(function(r){return r.json()}).then(function(l){
p.subs=l.map(function(x){return {id:String(x.index),name:[lname(x.lang),x.title||x.name].filter(Boolean).join(', '),url:'/subs/'+p.hash+'/'+p.id+'?track='+x.index+'&format=vtt'}});picks(p)}).catch(function(){})}
function plain(){v.src=u;near()}
function help(s){say('#pnote',esc(s)+' '+b('tcset',L.setup))}
p.help=help;
p.timer=setInterval(function(){tick(p)},500);
if(tc!=='on'){if(tc==='off'&&!/\.(mp4|m4v|webm)$/i.test(f.path))help(L.tcoff);else if(tc&&tc!=='off')help(L.tcbad+' '+tc+'.');return plain()}
say('#perr',L.prepare);
p.ac=canceller();ask1('/gst/'+p.hash+'/probe?index='+p.id,p.ac?{signal:p.ac.signal}:{}).then(function(r){return r.json()}).then(function(d){if(P!==p)return;var l=d.Tracks||[],own=/\.(mp4|m4v|webm)$/i.test(f.path);
p.auds=l.filter(function(x){return x.Type==='audio'});p.subs=[];
/* одна понятная браузеру дорожка и нет субтитров: ffmpeg не нужен */
if(own&&p.auds.length<2&&!l.some(function(x){return x.Type==='subtitle'})&&p.auds.every(function(x){return /^audio\/(mpeg|x-(opus|vorbis|flac))$/.test(x.CapsName)}))return plain();
picks(p);p.go()},function(e){if(P!==p)return;say('#perr','');say('#pnote',esc(L.tcno+' '+e.message));plain()})}

function stopplay(){var p=P,v=p&&p.v;P=null;if(p){clearInterval(p.timer);if(p.ac)p.ac.abort();if(p.s)p.s.stop();v.onerror=null;v.pause();v.removeAttribute('src');v.load()}box.hidden=true;box.innerHTML='';poll()}

/* выбор дорожки и субтитров: виден, когда есть из чего выбирать */
function picks(p){if(P!==p)return;var one=function(id,n,l,v){return '<label>'+n+'<select id="'+id+'">'+opts(l,v)+'</select></label>'};
$('#psel').innerHTML=(p.auds.length>1?one('aud',L.sound,p.auds.map(function(t,i){return [String(i),aname(t,i)]}),String(p.aud)):'')+(p.subs.length?one('sub',L.subs,[['',L.nosubs]].concat(p.subs.map(function(s){return [s.id,s.name]})),p.sub):'')}

/* Субтитры рисует сам браузер, мы только подаём реплики. Файл рядом с фильмом приходит целиком, дорожка
из фильма — кусками вслед за видео. */
function subs(p){if(!p.track)p.track=p.v.addTextTrack('subtitles',L.subs);p.track.mode='showing';var c=p.track.cues;while(c&&c.length)p.track.removeCue(c[0]);p.got={};
if(!p.sub){p.track.mode='hidden';return}
var s=p.subs.filter(function(s){return s.id===p.sub})[0];if(s.url)load1(p,s.url,'all',0,2);else tick(p)}
function load1(p,url,i,at,sure){var k=p.sub,got=p.got;got[i]=sure;p.busy=true;
return ask1(url).then(function(r){return r.text()}).then(function(t){if(P===p&&p.sub===k&&p.got===got)cues(p.track,t,at,i==='all')}).catch(function(e){if(i==='all')fail(e);else delete got[i]}).then(function(){p.busy=false})}
/* время — только с начала строки: на длинной строке из цифр поиск с каждого места подвесил бы вкладку */
function cues(track,text,at,all){if(track.cues)text.replace(/\r/g,'').split(/\n\n+/).forEach(function(x){
var m=/(?:^|\n)[ \t]*(?:(\d+):)?(\d+):(\d+)[.,](\d{3})[ \t]+-->[ \t]+(?:(\d+):)?(\d+):(\d+)[.,](\d{3})[^\n]*\n([^]+)/.exec(x),sec=function(i){return at+(m[i]||0)*3600+m[i+1]*60+ +m[i+2]+m[i+3]/1e3};
if(m&&(all||![].some.call(track.cues,function(c){return Math.abs(c.startTime-sec(1))<.01&&c.text===m[9]})))track.addCue(new VTTCue(sec(1),sec(5),m[9]))})}

/* какой кусок идёт в эту секунду */
function piece(p,t){for(var i=0;i<p.ends.length-1&&p.ends[i]<=t;i++);return i}
/* до какого места загружено без перерыва, начиная с t; ничего нет — само t */
function edge(v,t){for(var i=0,r=v.buffered,e=t;i<r.length;i++)if(r.start(i)<=e+.3&&r.end(i)>e)e=r.end(i);return e}
/* Дважды в секунду: реплики на 20 секунд вперёд, но только там, где видео уже пришло: раньше ffmpeg до них не
дошёл, и сервер ответил бы пустым куском. Реплика приходит чуть позже своего видео, поэтому кусок у самого края
загруженного (got 1) спросим ещё раз; разрывы в записи, раз в 30 секунд — «ещё смотрим» */
function tick(p){var v=p.v,t=v.currentTime,i,n,r=v.buffered;
/* субтитры выключили в меню самого браузера */
if(p.sub&&p.track.mode==='disabled'){p.sub='';picks(p)}
if(!p.s)return;if(++p.beat%60===0)fetch(p.s.root+'heartbeat').catch(function(){});if(!p.ends.length)return;
if(p.sub&&!p.busy)for(i=piece(p,t),n=edge(v,t);n>t&&i<p.ends.length&&(i?p.ends[i-1]:0)<Math.min(n,t+20);i++){var far=n>Math.min(p.ends[i]+6,p.ends[p.ends.length-1]-.5);if(!p.got[i]||far&&p.got[i]===1){load1(p,p.s.root+'subs/'+p.sub+'/'+i+'.vtt',i,i?p.ends[i-1]:0,far?2:1);break}}
/* стоим, а дальше уже загружено: в записи разрыв. Маленький проходим сразу, большой — подождав */
p.stuck=v.readyState<3&&r.length&&r.end(r.length-1)>t+.1&&edge(v,t)-t<.1?p.stuck+1:0;
if(p.stuck)for(i=0;i<r.length;i++)if(r.start(i)>t){if(r.start(i)-t<1||p.stuck>4)v.currentTime=r.start(i)+.01;break}}

/* Загрузчик: список кусков → куски → <video>. Своего достаточно вместо библиотеки: сервер тоже наш,
список всегда целый, качество одно. Без MediaSource (iPhone) то же играет сам браузер.
gen растёт с каждой перемоткой: всё начатое до неё бросаем. */
function stream(p,at){var v=p.v,root='/gst/'+p.hash+'.'+p.sid+'/',master='/gst/'+p.hash+'/master.m3u8?index='+p.id+'&audio='+p.aud+'&sid='+p.sid,MS=window.MediaSource,ms,sb,url,ac,gen=0,now=-1,fails=0,timer;
function get(u){ac=canceller();return ask1(u,ac?{signal:ac.signal}:{})}
function open(t){return get(master+'&seconds='+Math.floor(t)).then(function(r){return r.text()})}
/* место прошлого зрителя, хоть бы и нас самих, сервер отдаёт через 20 секунд тишины */
function first(n){return open(at).catch(function(e){if(e.status!==503||n>12||gone(0))throw e;return wait(2000).then(function(){if(gone(0))throw e;return first(n+1)})})}
function stop(){gen=-1;clearTimeout(timer);if(ac)ac.abort();v.removeEventListener('seeking',seek);if(url)URL.revokeObjectURL(url)}
function gone(g){return g!==gen||P!==p}
function start(){v.addEventListener('loadedmetadata',function f(){v.removeEventListener('loadedmetadata',f);if(gen<0)return;p.wait=false;if(at)v.currentTime=at})}
function lost(e){now=-1;told(e)}
function told(e){if(gen>=0&&P===p&&e.name!=='AbortError')say('#perr',esc(L.lost+' '+(e instanceof TypeError?L.offline:e.message)))}
function idle(){return sb.updating?wait(20).then(idle):Promise.resolve()}
/* действие с буфером и ожидание его конца */
function op(f){return new Promise(function(ok,no){sb.onupdateend=ok;sb.onerror=function(){no(new Error(L.noplay))};try{f()}catch(e){no(e)}})}
/* просмотренное старше keep секунд — из памяти */
function trim(keep){var r=v.buffered,t=v.currentTime-keep;return r.length&&r.start(0)<t-1?op(function(){sb.remove(0,t)}):Promise.resolve()}
/* память браузера полна — ждём, пока фильм дойдёт дальше */
function put(d,g){return op(function(){sb.appendBuffer(d)}).catch(function(e){if(e.name!=='QuotaExceededError'||gone(g))throw e;return trim(5).then(function(){return wait(500)}).then(function(){if(gone(g))throw e;return put(d,g)})})}
/* конец загруженного, даже если до него есть дырка: иначе за ней качали бы без остановки */
function tail(){var r=v.buffered,t=v.currentTime;return r.length?Math.max(t,r.end(r.length-1)):t}
function room(g){return gone(g)||tail()-v.currentTime<30?Promise.resolve():wait(500).then(function(){return room(g)})}
function load(i,g){now=i;if(i>=p.ends.length){if(ms.readyState==='open')ms.endOfStream();return}
room(g).then(function(){if(gone(g))throw 0;return get(root+'seg/'+i+'.m4s')}).then(function(r){var d=r.body.getReader();
return (function next(){return d.read().then(function(x){if(gone(g))throw 0;if(!x.done)return put(x.value,g).then(next)})})()})
.then(function(){if(fails>10)say('#perr','');fails=0;return trim(30)}).then(function(){if(!gone(g))load(i+1,g)}).catch(function(e){if(gone(g)||v.error)return;
/* долго не выходит — говорим почему, но пробуем дальше: связь может вернуться */
if(++fails>10)told(e);
/* сервер перезапустился или забыл нас — представляемся заново */
wait(fails>10?5000:fails>3?2000:500).then(function(){if(!gone(g))return e.status===404?open(v.currentTime):0}).catch(function(){}).then(function(){if(!gone(g))again(g)})})}
/* с того места, где кончается загруженное */
function again(g){try{sb.abort()}catch(e){}idle().then(function(){if(!gone(g))load(piece(p,tail()+.3),g)})}
function seek(){var t=v.currentTime,r=v.buffered,g;if(edge(v,t)>t||piece(p,t)===now&&(!r.length||t>=r.start(0)))return;
g=++gen;now=-1;fails=0;if(ac)ac.abort();clearTimeout(timer);
timer=setTimeout(function(){if(gone(g))return;try{sb.abort()}catch(e){}idle().then(function(){if(!gone(g))return op(function(){sb.remove(0,Infinity)})}).then(function(){if(!gone(g)&&p.sub)subs(p)}).then(function(){if(!gone(g))load(piece(p,v.currentTime),g)}).catch(lost)},250)}
say('#perr',L.prepare);
first(0).then(function(m){if(gone(0))return;var c=(/CODECS="([^"]*)"/.exec(m)||[])[1]||'',type='video/mp4; codecs="'+c+'"',re=/TYPE=SUBTITLES.*?NAME="((?:\\.|[^"\\])*)",LANGUAGE="([^"]*)".*\/subs\/(\d+)\.m3u8/g,x,l=[];
if(!MS||!MS.isTypeSupported(type)){if(!v.canPlayType('application/vnd.apple.mpegurl')||MS&&!v.canPlayType(type)){say('#perr','');return p.help(L.novideo.replace('{format}',vname(c)))}
start();v.src=master;return}
while(x=re.exec(m))l.push({id:x[3],name:[lname(x[2]),x[1].replace(/\\(.)/g,'$1')].filter(Boolean).join(', ')});
if(!p.subs.length&&l.length){p.subs=l;picks(p)}
return get(root+'video.m3u8?audio='+p.aud).then(function(r){return r.text()}).then(function(m){var n=0;p.ends=(m.match(/#EXTINF:[\d.]+/g)||[]).map(function(s){return n+=+s.slice(8)});return get(root+'init.mp4?audio='+p.aud)})
.then(function(r){return r.arrayBuffer()}).then(function(init){if(gone(0))return;ms=new MS();url=URL.createObjectURL(ms);start();
ms.addEventListener('sourceopen',function f(){ms.removeEventListener('sourceopen',f);if(gone(0))return;ms.duration=p.ends[p.ends.length-1];sb=ms.addSourceBuffer(type);
v.addEventListener('seeking',seek);now=piece(p,at);op(function(){sb.appendBuffer(init)}).then(function(){if(!gone(0))load(now,0)}).catch(lost)});v.src=url})})
.catch(lost);
return {root:root,stop:stop}}

function mset2(id,en,sets){var k='m.'+id;if(id==='password'){clearTimeout(timer);k='restart'}S.busy=k;var body={action:'set',id:id};if(en!==undefined)body.enabled=en;if(sets)body.settings=sets;
return api('/modules',body).then(function(m){if(tls(m))return;m.state==='failed'?msg(m.error,true):msg(L.saved);S.busy='';if(id==='web'&&!en){clearTimeout(timer);app.innerHTML='<div class="w"><p class="h">'+L.webgone+'</p></div>';poll=function(){};return}
return (id==='password'&&sets&&sets.password?signin(m.settings[0].value||'admin',sets.password).then(again):again()).then(function(){draw();poll();if(m&&m.state==='starting')setTimeout(function(){mods().then(draw)},1500)})},function(e){S.busy='';refuse(e);return mods().then(id==='password'&&en?ACT.pwon:draw).then(poll)})}
/* обычный порт больше не для страницы: открываем её по HTTPS */
function tls(m){var g={};if(m.id!=='https'||m.state!=='running'||location.protocol!=='http:')return;m.settings.forEach(function(s){g[s.key]=s.value});
if(g.redirect==='yes'||g.only==='yes'){location.href='https://'+location.hostname+':'+(g.port||(S.ssl||{}).port||8091)+'/'+location.hash;return 1}}
function ssl(a,d){return api('/ssl/'+a,d).then(function(d){S.ssl=d;msg(L.saved)},fail).then(draw)}
function again(){return Promise.all([mods(),api('/conf').then(conf,function(){})])}
function refuse(e){var d=e.data||{};if(d.lines)S.lines=d.lines;else fail(e)}
function ask(k){if(S.sure===k){S.sure='';return true}S.sure=k;draw();return false}

var ACT={
dlall:function(){if(!S.dl.path){S.q='download';msg(L.dlset);return go('settings')}dldo('add',{hash:S.open})},dlone:function(id){dldo('add',{hash:S.open,files:[+id]})},
dlpause:function(h){dldo('pause',{hash:h})},dlresume:function(h){dldo('resume',{hash:h})},dlcheck:function(h){dldo('check',{hash:h})},
dldel:function(h){S.sure='dldel:'+h;S.page?dlpaint():draw()},dlrem:function(k){k=k.split(':');dldo('remove',{hash:k[0],erase:k[1]==='1'})},dlforget:function(h){dldo('remove',{hash:h,forget:true})},
tztest:function(k){var f=S.tzf,r=S.tzr;if(k==='new'&&!tzok())return;r[k]=L.tzwait;draw();api('/torznab/test',k==='new'?{host:f.h.trim(),key:f.k.trim()}:{index:+k}).then(function(d){r[k]=d.success?L.tzgood:L.tzfail+' '+d.error},function(e){delete r[k];fail(e)}).then(draw)},
tzdel:function(k){if(S.sure!=='tzdel'+k)S.tzd=S.tz[k];var t=S.tzd;if(ask('tzdel'+k))tzput(function(l){var x=l[k]||{};if(!l[k]&&k>=l.length||x.Host!==t.Host||(x.Name||'')!==(t.Name||''))return;l.splice(k,1);return l})},
wafsave:function(){var e=S.wafe,me=location.hostname.toLowerCase();if((e.referers||'').toLowerCase().split('\n').some(function(l){l=l.trim().replace(/^https?:\/\//,'').replace(/^\[|\]?(:\d+)?\/?$/g,'').replace(/\.$/,'');return l&&('.'+me).slice(-l.length-1)==='.'+l}))return msg(L.wafself,true);
if((e.whitelist||e.blacklist)&&!ask('wafsave'))return;api('/waf').then(function(w){var o={};['whitelist','blacklist','referers'].forEach(function(k){o[k]=e[k]===undefined?w[k]||'':e[k]});return api('/waf',o)}).then(function(d){S.waf=d;S.wafe={};msg(L.saved)}).catch(fail).then(draw)},wafno:function(){S.wafe={};S.sure='';draw()},
unsee:function(){if(!ask('unsee'))return;var h=S.open;api('/viewed',{action:'rem',hash:h,file_index:-1}).then(seen,fail)},map:function(){S.map=!S.map;S.mapd=null;S.mapt=0;draw();poll()},
hint:function(k){S.hint[k]=!S.hint[k];draw()},grp:function(k){S.grp[k]=!S.grp[k];keep('grp',S.grp);draw()},
home:function(){go('')},back:function(){if(S.man)return go('manual');if(!S.page)return go('');S.dsel='';if(location.hash==='#downloads')dlpaint();else go('downloads')},more:function(){S.more=!S.more;draw();if(S.more){$('#an').focus();pfind('a')}},man:function(){go(S.man===null?'manual':'')},mai:function(){copy(location.origin+'/llms.txt')},set:function(){go(S.set?'':'settings')},open:function(h){go(h)},
file:function(){$('#file').click()},unfind:function(){S.found=null;draw()},fmore:function(){S.fmax+=100;draw()},take:function(i){var r=S.found[i];if(!r.Magnet&&!r.Link)return msg(L.nolink,true);add({link:r.Magnet||r.Link,title:r.Title})},
play:function(id){play(id)},stopplay:stopplay,tcset:function(){stopplay();S.q='transcode';go('settings')},copy:function(id){var t=P?P.t:cur();copy(ext(link(t,fileOf(id,t))))},magnet:function(){var t=cur();copy('magnet:?xt=urn:btih:'+t.hash+'&dn='+encodeURIComponent(t.title||t.name||''))},
early:function(id){var t=cur();msg(L.earlyon);fetch(link(t,fileOf(id)).replace(/&play$/,'&preload')).then(function(r){if(!r.ok)throw new Error(r.status);msg(L.ready)}).catch(fail);setTimeout(poll,500)},
probe:function(id){var k=S.open+':'+id;S.tracks[k]=L.loading;draw();api('/ffp/'+S.open+'/'+id).then(function(d){S.tracks[k]=((d.streams||[]).map(function(s){var g=s.tags||{};return [s.codec_type,s.codec_name,s.width?s.width+'×'+s.height:'',s.channels?s.channels+' ch':'',g.language,g.title].filter(Boolean).join(' ')}).join('; '))||L.none;draw()},function(e){delete S.tracks[k];fail(e);draw()})},
ren:function(){S.ren=!S.ren;PK.r={l:[],n:0,t:true};draw();if(S.ren)pfind('r',!cur().poster)},
pset:function(v){var k=v.charAt(0),s=PK[k];s.n++;s.t=true;pset(k,s.l[+v.slice(1)])},pclr:function(k){PK[k].n++;PK[k].t=true;pset(k,'')},pfind:function(k){pfind(k)},plang:function(k){PL=plang()==='ru'?'en':'ru';pks(k);pfind(k,true)},shut:function(){tor('drop',{hash:S.open}).then(function(){msg(L.closed);poll()},fail)},
/* список загрузок мог устареть: перед удалением спрашиваем его заново */
del:function(){var h=S.open,y=S.sure==='del';if(delhas(dlof(h)))return delask();S.sure='del';draw();dlload().then(function(){if(S.open!==h||S.sure!=='del')return;if(delhas(dlof(h)))delask();else if(y)delrun(h)})},
delgo:function(how){delrun(S.open,how)},delno:function(){S.sure='';draw()},
wipe:function(){var y=S.sure==='wipe';if(wipel().length)return wipeask('wipef');S.sure='wipe';draw();dlload().then(function(ok){if(S.sure!=='wipe')return;if(!ok){S.sure='';draw();return msg(L.offline,true)}if(wipel().length)wipeask('wipef');else if(y)wiperun()})},wipego:wiperun,
stop:function(){if(ask('stop'))api('/shutdown/web').then(function(){msg(L.stopped);draw()},fail)},
ssl:function(a){if(a!=='file')return a==='regenerate'&&!ask('ssl')?0:ssl(a,{});var i=document.createElement('input');i.type='file';i.multiple=true;
i.onchange=function(){Promise.all([].map.call(i.files,function(f){return f.text()})).then(function(l){var f=new FormData();l.forEach(function(t){if(/PRIVATE KEY/.test(t))f.set('key',new Blob([t]));if(/BEGIN CERT/.test(t))f.set('cert',new Blob([t]))});if(!f.has('key')||!f.has('cert'))throw new Error(L.certtwo);ssl('upload',f)}).catch(fail)};i.click()},
weboff:function(){S.sure='';mset2('web',false)},
undo:function(){clean();draw()},def:function(k){put1(k,usual(byKey(k)));draw()},reset:reset,
check:function(){if(S.chk===1)return;S.chk=1;draw();api('/check',{}).then(function(d){S.chk=d.checks||[]},function(e){S.chk=null;fail(e)}).then(draw)},
upd:function(){S.upd=1;draw();api('/update',{action:'check'}).then(function(d){S.upd=d},function(e){S.upd=null;fail(e)}).then(draw)},
updgo:function(){if(!ask('updgo'))return;api('/update',{action:'install',version:S.upd.latest}).then(function(d){d.latest=S.upd.latest;S.upd=d;draw();updpoll()},function(e){fail(e);draw()})},
updnow:function(){api('/update',{action:'now'}).catch(fail)},
notest:function(){S.sure='';draw()},
pwon:function(){S.pw=true;draw();$('#pp').focus()},pwno:function(){S.pw=false;S.pp='';draw()},pwlater:function(){S.offer=false;draw();api('/password',{decline:true}).catch(fail)},
test:function(){var h=S.open;if(S.test[h]===1||!ask('test'))return;S.test[h]=1;draw();
tor('get',{hash:h}).then(function(){poll();return api('/speed',{hash:h})}).then(function(r){S.test[h]=r},function(e){delete S.test[h];if(L['test'+e.status])e.message=L['test'+e.status];fail(e)}).then(draw)},
net:function(){if(S.net===L.testing)return;S.net=L.testing;draw();var n=0,m=0,t=0,over,c=new AbortController();
fetch('/download/100000',{cache:'no-store',signal:c.signal}).then(function(r){if(!r.ok)throw new Error(r.status);var d=r.body.getReader();t=performance.now();
return new Promise(function(ok,no){setTimeout(ok,1e4);(function next(){d.read().then(function(x){if(over)return;if(x.done)return ok();n+=x.value.length;if(n-m<2e7)return next();m=n;setTimeout(next)}).catch(no)})()})})
.then(function(){over=1;S.net=rate(n/(performance.now()-t)*1e3);c.abort()},function(e){S.net='';fail(e)}).then(draw)},
mdef:function(k){var i=k.indexOf('.'),o={};o[k.slice(i+1)]=null;mset2(k.slice(0,i),undefined,o)},
cplines:function(){copy(S.lines)},nolines:function(){S.lines='';draw()},norevert:function(){S.sure='';draw()},
revert:function(){var y=!!(S.ask&&S.ask.undo);if(!y&&!ask('revert'))return;S.ask=null;api('/conf',{undo:true,confirm:y,stamp:S.conf.stamp}).then(function(d){clean();conf(d);msg(L.reverted);return mods()},function(e){if(e.data&&e.data.confirm){S.ask=e.data;S.ask.undo=true}else{S.sure='';refuse(e);return again()}}).then(function(){draw();poll()})},
restart:function(){if(!ask('restart'))return;var c=S.conf,it=byKey('server.port'),to=it.waiting&&location.port===c.port?location.protocol+'//'+location.hostname+':'+it.value+'/':'',n=0;
api('/restart',{}).then(function(){clearTimeout(timer);S.busy='restart';bar.hidden=true;app.innerHTML='<div class="w"><p class="h" id="wait">'+L.restarting+(to?' <a href="'+esc(to)+'">'+esc(to)+'</a>':'')+'</p></div>';
if(to)return setTimeout(function(){location.href=to},6000);
(function look(){setTimeout(function(){fetch('/echo').then(function(r){if(!r.ok)throw 0;location.reload()}).catch(function(){if(++n<40)look();else put($('#wait'),L.nostart)})},n?1000:2500)})()},fail)},
save:function(){var y=!!S.ask&&!S.ask.undo,j=S.mres;S.busy='save';S.ask=null;S.bad={};draw();
api('/conf',{set:S.edit,modules:j,confirm:y}).then(function(){clean();msg(L.saved);return again()},
function(e){var d=e.data||{};if(d.errors){S.bad=d.errors;Object.keys(S.bad).forEach(function(k){S.grp[k.split('.')[0]]=true});msg(L.fix,true)}else if(d.confirm)S.ask=d;else refuse(e)}).then(function(){S.busy='';draw();var x=$('.bad');if(x)x.focus();poll()})}};
function clean(){S.edit={};S.bad={};S.mres=[];S.kept=false;S.ask=null}

document.addEventListener('click',function(e){var x=e.target;while(x&&x!==document&&!(x.getAttribute&&x.getAttribute('data-a')))x=x.parentNode;if(!x||x===document){return}
var a=x.getAttribute('data-a'),i=a.indexOf(':'),n=i<0?a:a.slice(0,i);if(S.sure&&n!==S.sure&&a.replace(':','')!==S.sure&&n!=='weboff'&&!S.ask){S.sure='';}ACT[n](i<0?'':a.slice(i+1))});
function isLink(v){return /^(magnet:|https?:\/\/|torrs:\/\/|[0-9a-f]{40}$|[a-z2-7]{32}$)/i.test(v)}
document.addEventListener('submit',function(e){e.preventDefault();if(e.target.id==='dlnew')return dllink();if(e.target.id==='add'){var v=$('#link').value.trim();if(!v)return $('#link').focus();
if(isLink(v))add({link:v});else if(mod('search_torznab')||mod('search_rutor'))find(v);else msg(L.notlink,true)}
if(e.target.id==='tz'&&tzok()){var z=S.tzf,c=(z.c||'').trim();tzput(function(l){l.push({Host:z.h.trim(),Key:z.k.trim(),Name:(z.n||'').trim(),Categories:/^all$/i.test(c)?'':c,CatType:/^all$/i.test(c)?'all':c?'manual':'default'});return l},true)}
if(e.target.id==='pw'&&S.busy!=='restart'){var u=S.pu.trim(),p=S.pp;clearTimeout(timer);S.busy='restart';
api('/password',{user:u,password:p}).then(function(){return signin(u,p)}).then(function(){S.pw=false;S.pp='';msg(L.saved);return again()}).catch(fail).then(function(){S.busy='';draw();poll()})}
if(e.target.id==='ren'){var t=cur();tor('set',{hash:t.hash,title:$('#name').value.trim(),poster:$('#poster').value.trim(),category:$('#tcat').value}).then(function(){S.ren=false;rev='';msg(L.saved);poll()},fail)}});
document.addEventListener('input',function(e){var x=e.target;if(x.id==='q'){S.q=x.value;$('#out').innerHTML=groups()}else if(x.id==='mq'){S.mq=x.value;$('#toc').innerHTML=mrows()}else if(x.id==='fq'){S.fq=x.value;$('#rows').innerHTML=rows();nums()}else if(/^(pu|pp|an|ap)$/.test(x.id)){S[x.id]=x.value;if(x.id==='an')plater('a');if(x.id==='ap')phand('a')}else if(x.id==='link')plater('a');else if(x.id==='name')plater('r');else if(x.id==='poster')phand('r');else if(x.getAttribute('data-z'))S.tzf[x.getAttribute('data-z')]=x.value;else if(x.getAttribute('data-w')){S.wafe[x.getAttribute('data-w')]=x.value;$('#wafrow').hidden=false}});
document.addEventListener('focusout',function(e){var x=e.target;if(DR||x._raw===undefined)return;var same=x._raw===x.value;x._raw=undefined;if(same)x.dispatchEvent(new Event('change',{bubbles:true}))});
document.addEventListener('change',function(e){if(DR)return;var x=e.target,o=x.getAttribute('data-o'),m=x.getAttribute('data-m'),ms=x.getAttribute('data-ms'),v;
if(x.id==='preu')return preswap(x.value);
if(o){v=x.type==='checkbox'?(x.checked?'yes':'no'):x.value.trim();
/* сразу не перерисовываем, если человек уже открывает выбор единицы: список закрылся бы */
if(o===PRE&&$('#preu')){m=v.replace(',','.');if(/^\d+(\.\d+)?$/.test(m))S.pret=v=preput(m,$('#preu').value);S.preu=$('#preu').value;put1(o,v);return PREO?panel():draw()}
put1(o,v);return draw()}
if(m){if(m==='web'&&!x.checked){S.sure='web';return draw()}return mset2(m,x.checked)}
if(ms){var t=x.getAttribute('data-t'),s={};v=t==='bool'?x.checked:t==='int'?+x.value:t==='list'?x.value.split(',').map(function(q){return q.trim()}).filter(Boolean):x.value;s[x.getAttribute('data-k')]=v;return mset2(ms,undefined,s)}
if(x.hasAttribute('data-df'))return dlfile(x);if(x.hasAttribute('data-nf')){S.nw.off[+x.getAttribute('data-nf')]=!x.checked;return dlnums()}
if(x.hasAttribute('data-seen')){var id=+x.getAttribute('data-seen'),h=S.open;api('/viewed',{action:x.checked?'set':'rem',hash:h,file_index:id}).then(seen,fail);return}
switch(x.id){case 'file':if(x.files.length)(S.page?dlupload:upload)([].slice.call(x.files));x.value='';break;case 'dlfs':ACT.dlfl(x.value);break;
case 'cat':S.cat=x.value;draw();break;case 'ac':S.ac=x.value;break;case 'src':S.src=x.value;break;case 'fsort':S.fsort=x.value;S.found=order(S.found);draw();break;case 'sort':LS.sort=x.value;keep('sort',LS.sort);draw();break;case 'aud':P.aud=+x.value;P.go();break;case 'sub':P.sub=x.value;P.text();break;case 'season':S.season[S.open]=+x.value;draw();break;case 'allf':S.allf=x.checked;draw();break;
case 'hints':S.hints=x.checked;keep('hints',S.hints);draw();break;case 'dark':LS.theme=x.value;keep('theme',LS.theme);draw();break;
case 'posters':LS.posters=x.checked;keep('posters',LS.posters);draw();break;case 'pl':LS.player=x.value;keep('player',LS.player);draw();break;
case 'lang':LS.lang=x.value;keep('lang',LS.lang);lang().then(draw);break}});
/* файлы .torrent можно бросить на страницу */
document.addEventListener('dragover',function(e){if([].indexOf.call(e.dataTransfer.types,'Files')>=0)e.preventDefault()});
document.addEventListener('drop',function(e){var l=e.dataTransfer.files;if(!l.length)return;e.preventDefault();l=[].filter.call(l,function(f){return /\.torrent$/i.test(f.name)});l.length?(S.page?dlupload:upload)(l):msg(L.badfile,true)});
document.addEventListener('keydown',function(e){if(e.key==='Escape'&&!box.hidden)stopplay()});

/* чужой перевод может быть неполным: недостающее берём из английского */
function merge(a,z){var o={},k;for(k in a)o[k]=z&&z[k]!=null&&typeof z[k]===typeof a[k]?(typeof a[k]==='object'&&!Array.isArray(a[k])?merge(a[k],z[k]):Array.isArray(a[k])?a[k].map(function(x,i){return typeof z[k][i]==='string'&&z[k][i]&&whole(x,z[k][i])?z[k][i]:x}):typeof a[k]==='string'&&!whole(a[k],z[k])?a[k]:z[k]):a[k];return o}
/* в переводе потеряна подстановка вида {size}: вместо такой строки берём английскую */
function whole(a,z){return (a.match(/\{\w+\}/g)||[]).every(function(m){return z.indexOf(m)>=0})}
function safe(o){if(typeof o==='string')return o.replace(/[<>&"']/g,function(c){return '‹›＆”’'['<>&"\''.indexOf(c)]});if(Array.isArray(o))return o.map(safe);var r={},k;for(k in o)r[k]=k==='m'||k==='s'||k==='g'?o[k]:safe(o[k]);return r}
function lang(){if(LANG[LS.lang]){L=LANG[LS.lang];return Promise.resolve()}return api('/lang/'+LS.lang+'.json').then(function(d){L=safe(merge(LANG.en,d))},function(){LS.lang='en';L=LANG.en})}
if(SYS&&SYS.addListener)SYS.addListener(function(){if(LS.theme==='auto')draw()});
lang().then(mods).then(route);
