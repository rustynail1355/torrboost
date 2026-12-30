/* Вкладка «Загрузки»: список скачиваний в виде торрент-клиента. Поля и действия — `/downloads` в server/src/downloads.rs.
S.dl — весь список, S.dd — подробности выбранной раздачи, S.dsel — она сама, S.nw — новая раздача, у которой выбирают файлы.
Незнакомого или недостающего поля страница не боится: подпись тогда берёт из state, столбец оставляет пустым. */
var DLF={all:0,load:['loading','slowed','yields','checking'],wait:['waiting','info','stalled'],paused:['paused'],seed:['seeding','seed_waiting'],done:0,bad:['blocked']};
S.dlf='all';S.dlt1='files';S.dsel=S.dfirst='';S.dd=S.nw=S.warn=null;
/* {имя} в надписи — на его место */
function fill(t,o){return t.replace(/\{(\w+)\}/g,function(m,k){return o[k]===undefined?m:o[k]})}
function narrow(){return window.innerWidth<=760}
function dlnow(r){if(r.now&&L.dlnow[r.now]!==undefined)return r.now;return r.checking!=null?'checking':r.error?'blocked':r.state==='queue'?r.loading?'loading':'waiting':r.state==='seed'?'seeding':r.state}
/* После перезапуска сервер не знает, сколько скачано, пока не откроет раздачу: у скачанной это всё, у остальных спросим
перед стиранием. known присылает только новый сервер */
function dlfix(r){if(r&&!r.known&&!r.have&&(r.state==='seed'||r.state==='done'))r.files.forEach(function(f){r.have+=f.have=f.size;f.done=true});return r}
function dlblind(r){return !r.have&&r.known!==true&&r.info!==false}
/* смотреть нельзя: файлов или папки нет. Мало места просмотру не мешает */
function dlbad(r){return dlnow(r)==='blocked'&&r.why!=='no_space'}
function dlin(k,r){return k==='all'||(k==='done'?r.state==='seed'||r.state==='done':DLF[k].indexOf(dlnow(r))>=0)}
function dllist(){return (S.dl&&S.dl.list||[]).filter(function(r){return dlin(S.dlf,r)})}
function dlby(h){return (S.dl&&S.dl.list||[]).filter(function(r){return r.hash===h})[0]}
/* выбранная остаётся выбранной, даже если из-под фильтра уже ушла; на ПК без выбора — первая */
function dlcur(){var r=dlby(S.dsel);if(!r&&!narrow()&&(r=dlby(S.dfirst)||dllist()[0]))S.dfirst=r.hash;return r||null}
function dbase(p){return base(/^([a-z]:|\\\\)/i.test(p)?p.replace(/\\/g,'/'):p)}
/* подробности есть не всегда: прежний сервер отвечает на тот же адрес всем списком */
function dlmore(r){return S.dd&&S.dd.hash===r.hash?S.dd:{}}
/* невыбранные файлы, номер и имя: из подробностей, а без них — из списка раздач */
function dlothers(r){var m=dlmore(r).others,t,has={},no=function(f){return !has[f.id]};t=(S.list||[]).filter(function(t){return t.hash===r.hash})[0];r.files.forEach(function(f){has[f.id]=1});if(m)return m.filter(no);return t?files(t).filter(no).map(function(f){return {id:f.id,path:f.path,size:f.length}}):[]}
/* раздача для плеера и ссылок: из общего списка её могли и удалить */
function dltor(r){return {hash:r.hash,title:r.title,name:r.title,file_stats:r.files.concat(dlothers(r)).map(function(f){return {id:f.id,path:dbase(f.path),length:f.size}}).sort(function(a,z){return a.id-z.id})}}
function span(s){var m=Math.max(1,Math.round(s/60)),h=Math.floor(m/60),d=Math.floor(h/24),u=L.dltime;return d?d+' '+u[0]+(h%24?' '+h%24+' '+u[1]:''):h?h+' '+u[1]+(m%60&&h<10?' '+m%60+' '+u[2]:''):m+' '+u[2]}
function when(s){return new Date(s*1000).toLocaleString(LS.lang,{day:'numeric',month:'short',hour:'2-digit',minute:'2-digit'})}
function pc(r){return r.size?Math.min(100,Math.floor(r.have*100/r.size)):0}
function dlsay(r){var n=dlnow(r),s=L.dlnow[n];if(s===undefined)s=n;
return n==='blocked'?L.dlwhy[r.why]||r.error||s:n==='checking'&&r.checking?fill(L.dlcheckleft,{size:size(r.checking)}):n==='stalled'&&r.retry!=null?fill(L.dlretry,{time:span(r.retry)}):r.up&&n==='seeding'?fill(L.dlseedup,{size:size(r.up)}):r.up&&n==='done'?fill(L.dldoneup,{size:size(r.up)}):s}
function pbar(r){var n=dlnow(r);return '<div class="pb'+(n==='loading'||n==='slowed'||n==='seeding'||n==='done'?'':' z0')+'"><i style="width:'+pc(r)+'%"></i></div>'}
function dlline(r){var a=[];if(r.size)a.push(r.known!==false&&r.have<r.size?fill(L.dlpart,{percent:pc(r),size:size(r.size)}):size(r.size));if(r.down_speed)a.push('↓ '+rate(r.down_speed));if(r.up_speed)a.push('↑ '+rate(r.up_speed));if(r.seeders&&dlnow(r)==='loading')a.push(fill(L.dlgive,{count:r.seeders}));if(r.eta)a.push(fill(L.dleta,{time:span(r.eta)}));return a.join(' · ')}
/* пишем только изменившееся: иначе раз в две секунды терялись бы щелчок и место в списке */
function up(e,h){if(!e||e._h===h)return;var f=document.activeElement,a=f&&e!==f&&e.contains(f)&&(f.id?'#'+f.id:'button[data-a="'+f.getAttribute('data-a')+'"]');e._h=h;e.innerHTML=h;if(a&&(f=e.querySelector(a)||e.querySelector(/dlpause/.test(a)?a.replace('dlpause','dlresume'):a.replace('dlresume','dlpause'))||e.querySelector('[data-a=dlno]')||e.querySelector('[data-a^="dldel:"]')))f.focus({preventScroll:true})}

function dlpage(){return '<div id="dlv"><div class="ad"><form id="dlnew" class="row"><input id="link" class="g" placeholder="'+L.ph+'" aria-label="'+L.ph+'" autocomplete="off" autocapitalize="off"><button>'+L.dl+'</button>'+b('file',L.file)+'<input id="file" type="file" accept=".torrent" multiple hidden></form><div id="dln"></div></div><p id="dly" class="yl" hidden><b>'+L.dlyield+'</b> '+L.dlyieldh+'</p><nav class="fl" id="dlf" aria-label="'+L.dlstate+'"></nav><div class="mn"><div class="fs" id="dls"></div><div class="hd" id="dlh"></div><div id="dla"></div><div class="ls" id="dll"></div><div class="dw"><div id="dlk"></div><div class="dt" id="dld"></div></div></div><div class="ft" id="dlb"></div></div>'}
function dlcells(r){var w=dlnow(r),n=esc(r.title),c=r.info!==false;
return ['<span class="dim">'+(r.pos||'')+'</span>',b('dlopen:'+r.hash,n)+'<span class="dim'+(w==='blocked'?' err':'')+'" data-dl="'+r.hash+'">'+esc(dlsay(r))+'</span><div class="sm"><span class="dim">'+dlline(r)+'</span>'+(c&&r.known!==false?pbar(r):'')+'</div>',c?size(r.size):'',c&&r.known!==false?pc(r)+' %'+pbar(r):'',r.peers?fill(L.dlratio,{count:r.seeders||0,all:r.peers}):'',r.down_speed?rate(r.down_speed):'',r.up_speed?rate(r.up_speed):'',r.eta?span(r.eta):'',c&&r.files.some(playable)&&!dlbad(r)?b('dlplay:'+r.hash,L.watch,'w8',' aria-label="'+L.watch+': '+n+'"'):'']}
function dlacts(r){if(!r)return '';var h=r.hash,q=r.pos!=null,last=S.dl.list.filter(function(x){return x.pos!=null}).length,off=function(x){return x?' disabled':''},a=r.state==='queue'||r.state==='seed';
if(S.sure==='dllost:'+h)return '<div class="box"><p>'+fill(L.dllost,{name:esc(r.title)})+'</p><div class="row">'+b('dlforget:'+h,L.dlforget,'d')+b('dlno',L.cancel)+'</div></div>';
if(S.sure==='dldel:'+h)return '<div class="box"><p>'+fill(L.dlsure,{name:esc(r.title)})+'</p><div class="row">'+b('dlrem:'+h,L.dlkeep)+b('dlrem:'+h+':1',L.dlwipe,'d')+b('dlno',L.cancel)+'</div></div>';
return '<div class="row ac">'+b('dlplay:'+h,L.watch,'p',off(!r.files.some(playable)||dlbad(r)))+(r.state==='done'?'':b((a?'dlpause:':'dlresume:')+h,a?L.dlpause:L.dlresume))+(q?b('dlmove:top:'+h,L.dltop,'',off(r.pos===1))+b('dlmove:up:'+h,L.dlhigh,'',off(r.pos===1))+b('dlmove:down:'+h,L.dllow,'',off(r.pos===last)):'')+(r.have||r.error?b('dlcheck:'+h,L.dlcheck,'',off(r.checking!=null)):'')+'<span class="v"></span>'+b('dldel:'+h,L.dlrem,'d')+'</div>'}
function fsay(f,on){var z=size(f.size)||'0';return !on?fill(L.dlskip,{size:z}):f.done?fill(L.dlondisk,{size:z}):f.have&&f.size?fill(L.dlpart,{percent:Math.floor(f.have*100/f.size),size:z}):z}
function dlfiles(r){if(r.info===false)return '<p class="dim">'+L.dlnoinfo+'</p>';
/* снимать файлы умеет только новый сервер; он же присылает now */
var old=!r.now,w=S.warn&&S.warn.hash===r.hash?S.warn:null,l=r.files.map(function(f){return [f,true]}).concat(dlothers(r).map(function(f){return [f,false]})).sort(function(a,z){return a[0].id-z[0].id});
return (w?'<div class="box"><p>'+fill(dlblind(r)?L.dlwarnq:L.dlwarn,{name:esc(w.name)})+'</p><div class="row">'+b('dloff:'+r.hash+':'+w.id,L.dloff,'d')+b('dlno',L.cancel)+'</div></div>':'')+'<p class="dim">'+fill(L.dlpick,{count:r.files.length,all:l.length,size:size(r.size)||'0'})+'</p>'+l.map(function(x){var f=x[0],n=esc(dbase(f.path));return '<div class="fr'+(x[1]?'':' off')+'"><input type="checkbox" id="df'+f.id+'" data-h="'+r.hash+'" data-df="'+f.id+'"'+(x[1]?' checked':'')+(old&&x[1]?' disabled':'')+' aria-label="'+L.dl+': '+n+'"><span class="n">'+n+'</span><span class="x" data-dx="'+f.id+'"></span>'+(playable(f)&&!dlbad(r)?b('dlplay:'+r.hash+':'+f.id,L.watch,'',' aria-label="'+L.watch+': '+n+'"'):'')+'</div>'}).join('')}
function table(h,l){return '<div class="tw"><table><thead><tr>'+h.map(function(x){return '<th class="'+(x[1]||'')+'">'+x[0]+'</th>'}).join('')+'</tr></thead><tbody>'+l.map(function(r){return '<tr>'+r.map(function(c,i){return '<td class="'+(h[i][1]||'')+'">'+c+'</td>'}).join('')+'</tr>'}).join('')+'</tbody></table></div>'}
function dlpeers(l){return l.length?table([[L.dladdr,'nm'],[L.dlprog,'nm h2'],[L.dlhas],['↓'],['↑']],l.map(function(p){return [esc(p.addr),esc(p.client),Math.round((p.has||0)*100)+' %',p.down_speed?rate(p.down_speed):'',p.up_speed?rate(p.up_speed):'']})):'<p class="dim">'+L.dlnopeers+'</p>'}
function dltrack(l){return l.length?table([[L.dltrack,'nm'],[L.dlstate,'nm'],[L.dlnext]],l.map(function(t){return [esc(t.host),t.state==='failed'?'<span class="err">'+L.dltr.failed+'</span>':esc(L.dltr[t.state]||t.state),t.next!=null?span(t.next):'']})):'<p class="dim">'+L.dlnotrack+'</p>'}
function dlabout(r){var f=r.files[0];return '<dl class="kv">'+[[L.dlstate,dlsay(r)],[L.dlgot,r.size?fill(L.dlratio,{count:size(r.have)||'0',all:size(r.size)}):''],[L.dlgiven,r.state==='seed'||r.state==='done'?size(r.up)||'0':''],[L.dlfolder,f?f.path.replace(/[\/\\][^\/\\]*$/,''):S.dl.path],[L.dladded,r.added?when(r.added):''],[L.dlfin,r.finished?when(r.finished):''],[L.dlhash,r.hash]].filter(function(x){return x[1]}).map(function(x){return '<dt>'+x[0]+'</dt><dd>'+esc(x[1])+'</dd>'}).join('')+'</dl>'}
/* новая раздача: сначала галочки, потом загрузка */
function dlnew(){var n=S.nw;if(!n)return '';if(!n.files)return '<div class="box bx"><p>'+L.dlwaitinfo+'</p><div class="row">'+(n.link||n.hash?b('dladd:all',L.dlnowait,'p',n.busy?' disabled':''):'')+b('dlcancel',L.cancel)+'</div></div>';
return '<div class="box bx"><h2>'+esc(n.title)+'</h2><p class="dim" id="dnc"></p><div class="nf">'+n.files.map(function(f){var p=esc(f.path.split('/').slice(1).join(' / ')||f.path);return '<label class="fr"><input type="checkbox" id="nf'+f.id+'" data-nf="'+f.id+'"><span class="n">'+p+'</span><span class="x">'+size(f.length)+'</span></label>'}).join('')+'</div><div class="row">'+b('dladd',L.dl,'p')+b('dlmark:1',L.dlevery)+b('dlmark',L.dlnone)+b('dlcancel',L.cancel)+'</div></div>'}
/* числа и галочки — отдельно от списка: иначе он прыгал бы к началу */
function dlnums(){var n=S.nw,on=0,s=0;if(!n||!n.files||!$('#dnc'))return;n.files.forEach(function(f){var y=!n.off[f.id],x=$('#nf'+f.id);if(y){on++;s+=f.length}if(x.checked!==y)x.checked=y});
put($('#dnc'),fill(L.dlpick,{count:on,all:n.files.length,size:size(s)||'0'})+' '+(S.dl.free!=null?fill(L.dlfree,{size:size(S.dl.free)||'0'})+'. ':'')+S.dl.path);$('[data-a=dladd]').disabled=!on||!!n.busy}
function dlbar(){var d=S.dl,l=d.list,n=function(a){return l.filter(function(r){return a.indexOf(dlnow(r))>=0}).length},c=function(k){return byKey('download.'+k)},sum=function(k){return d[k]!=null?d[k]:l.reduce(function(a,r){return a+(r[k]||0)},0)},of=function(t,a,k){var m=c(k),x=n(a);return t+' '+(m&&m.value!=='no'?fill(L.dlratio,{count:x,all:esc(val(m.value))}):x)},m=c('max');
return '<span>↓ <b>'+rate(sum('down_speed'))+'</b>'+(m?', '+(m.value==='no'?L.dlnomax:fill(L.dlmax,{speed:esc(val(m.value))})):'')+'</span><span>↑ <b>'+rate(sum('up_speed'))+'</b></span><span class="o">'+of(L.dlf.load,['loading','slowed','yields'],'active')+'</span><span class="o">'+of(L.dlf.seed,['seeding'],'seeds')+'</span>'+(d.free!=null?'<span>'+fill(L.dlfree,{size:size(d.free)||'0'})+'</span>':'')+b('dlset',L.settings)}

function dlpaint(){var d=S.dl,l,r,box=$('#dll'),t,keys,m;if(!S.page||!box)return;
if(!d)return up(box,'<p class="dim">'+(S.off?L.offline:L.loading)+'</p>');
l=dllist();r=dlcur();m=r?dlmore(r):{};app.firstChild.classList.toggle('sel',!!(S.dsel&&r));
$('#dly').hidden=!d.yields;up($('#dln'),dlnew());dlnums();
t=Object.keys(DLF).map(function(k){return [k,L.dlf[k],d.list.filter(function(r){return dlin(k,r)}).length]});
up($('#dlf'),t.map(function(x){return b('dlfl:'+x[0],x[1]+'<span>'+x[2]+'</span>','',' aria-pressed="'+(S.dlf===x[0])+'"')}).join(''));
up($('#dls'),'<select id="dlfs" aria-label="'+L.dlstate+'">'+opts(t.map(function(x){return [x[0],x[1]+', '+x[2]]}),S.dlf)+'</select>');
up($('#dlh'),r?'<h1>'+esc(r.title)+'</h1><p class="dim">'+esc(dlsay(r))+'</p><p class="dim">'+dlline(r)+'</p>'+(r.info===false?'':pbar(r)):'');
up($('#dla'),dlacts(r));
keys=l.map(function(r){return r.hash}).join();
if(!l.length)up(box,'<p class="dim no">'+(d.list.length?L.dlempty:d.path?L.dlnothing:L.dlnofolder+' '+b('dlset',L.dlpath))+'</p>');
else{up(box,'<table id="dlq" data-k="'+keys+'"><thead><tr>'+L.dlcol.concat('').map(function(h,i){return '<th class="c'+(i+1)+(i===1?' nm':'')+'">'+h+'</th>'}).join('')+'</tr></thead><tbody>'+l.map(function(r){return '<tr data-a="dlopen:'+r.hash+'">'+L.dlcol.concat('').map(function(h,i){return '<td class="c'+(i+1)+(i===1?' nm':'')+'"></td>'}).join('')+'</tr>'}).join('')+'</tbody></table>');
[].forEach.call(box.querySelectorAll('tbody tr'),function(e,i){e.className=l[i]===r?'cur':'';dlcells(l[i]).forEach(function(h,k){up(e.children[k],h)});if(l[i]===r)e.querySelector('button').setAttribute('aria-current','true');else e.querySelector('button').removeAttribute('aria-current')})}
t=[['files',L.files]].concat(m.peer_list?[['peers',L.peers]]:[],m.tracker_list?[['track',L.dltracks]]:[],[['about',L.dlabout]]);
var k=t.some(function(x){return x[0]===S.dlt1})?S.dlt1:'files';
up($('#dlk'),r?'<div class="tb">'+t.map(function(x){return b('dltab:'+x[0],x[1],'',' aria-pressed="'+(k===x[0])+'"')}).join('')+'</div>':'');
up($('#dld'),!r?'':k==='peers'?dlpeers(m.peer_list):k==='track'?dltrack(m.tracker_list):k==='about'?dlabout(r):dlfiles(r));
if(r&&k==='files'){r.files.forEach(function(f){put($('[data-dx="'+f.id+'"]'),fsay(f,true))});dlothers(r).forEach(function(f){put($('[data-dx="'+f.id+'"]'),fsay(f,false))})}
up($('#dlb'),dlbar())}

/* подробности спрашиваем только про выбранную и только пока вкладка открыта */
function dlinfo(){var r=S.page&&dlcur();if(!r)return Promise.resolve();return api('/downloads?hash='+r.hash).then(function(d){S.dd=d&&(d.list?d.list.filter(function(x){return x.hash===r.hash})[0]:d)||null;dlfix(S.dd);dlpaint()},function(){})}
/* описание новой раздачи: ждём файлы, потом напоминаем о себе, чтобы сервер её не закрыл */
function dlask(n){if(S.nw!==n||!S.page)return;tor('get',{hash:n.hash}).then(function(t){if(S.nw===n&&t&&t.file_stats&&t.file_stats.length&&!n.files){n.files=t.file_stats;n.title=t.title||t.name||n.title;dlpaint()}},function(){return S.nw===n&&dlagain(n)}).then(function(){setTimeout(function(){dlask(n)},n.files?1e4:1000)})}
var DLC=Promise.resolve();
function dlagain(n){return n.open().then(function(){if(S.nw!==n&&(!S.nw||S.nw.hash!==n.hash))dlcancel(n.hash)},function(){})}
function dlcancel(h){DLC=DLC.then(function(){return api('/downloads',{action:'cancel',hash:h})}).catch(function(){})}
function dlopen(open,link){var n=S.nw={hash:'',link:link,title:'',files:null,off:{},open:open};dlpaint();
return DLC.then(open).then(function(t){if(Array.isArray(t))t=t[0];if(!t||!t.hash)throw new Error(L.badfile);n.hash=t.hash;n.title=t.title||t.name||t.hash;if(S.nw!==n)return dlcancel(n.hash);dlask(n)}).catch(function(e){if(S.nw===n){S.nw=null;dlpaint()}fail(e)})}
function dlnopath(){if(S.dl&&!S.dl.path){msg(L.dlset);return true}}
function dlleave(){var n=S.nw;S.nw=null;if(n&&n.hash)dlcancel(n.hash)}
function dllink(){var v=$('#link').value.trim();if(!v)return $('#link').focus();if(!isLink(v))return msg(L.notlink1,true);if(dlnopath())return;dlleave();$('#link').value='';dlopen(function(){return tor('add',{link:v,save_to_db:false})},v)}
/* один файл — с выбором; несколько — целиком, друг за другом */
function dlupload(list){if(dlnopath())return;var one=function(x){var f=new FormData();f.append('file0',x);return api('/torrent/upload',f)};if(list.length===1){dlleave();return dlopen(function(){return one(list[0])},'')}
[].reduce.call(list,function(p,x){return p.then(function(){return one(x)}).then(function(t){if(Array.isArray(t))t=t[0];if(!t||!t.hash)throw new Error(L.badfile);return api('/downloads',{action:'add',hash:t.hash})}).then(dlset,dlfail)},Promise.resolve())}
function dlpick(h){S.dsel=h;S.warn=null;S.sure='';if(narrow())return go('downloads/'+h);history.replaceState(null,'','#downloads/'+h);dlpaint();dlinfo()}
function dlids(r){return r.files.map(function(f){return f.id})}
function dlfile(x){var r=dlby(x.getAttribute('data-h')),id=+x.getAttribute('data-df'),f;S.warn=null;if(!r)return dlpaint();f=r.files.filter(function(f){return f.id===id})[0];
/* новому серверу — весь набор: add у закрытой раздачи не сработал бы, а паузу снял бы. was — что видели мы: набор успели
поменять в другой вкладке — сервер откажет, а не сотрёт чужое */
if(x.checked)return (r.now?dldo('files',function(){var q=dlby(r.hash);return q&&{hash:q.hash,was:dlids(q),files:dlids(q).concat(id)}}):dldo('add',{hash:r.hash,files:[id]})).then(dlinfo);
if(r.files.length<2){x.checked=true;return msg(L.dllast,true)}
if(f&&!f.done&&(f.have||dlblind(r))){S.warn={hash:r.hash,id:id,name:dbase(f.path)};return dlpaint()}
dloff(r.hash,id,f&&f.done)}
/* полный новый набор — без этого файла */
function dloff(h,id,done){S.warn=null;dldo('files',function(){var r=dlby(h);if(!r)return;if(S.dd&&S.dd.hash===h&&S.dd.others)S.dd.others=S.dd.others.concat(r.files.filter(function(f){return f.id===id}));return {hash:h,was:dlids(r),files:dlids(r).filter(function(x){return x!==id})}}).then(function(d){if(d&&done)msg(L.dlstays);return dlinfo()})}

ACT.dlpage=function(){go('downloads')};ACT.dlopen=dlpick;ACT.dlfl=function(k){S.dlf=k;S.dsel=S.dfirst='';S.warn=null;history.replaceState(null,'','#downloads');dlpaint();dlinfo()};ACT.dltab=function(k){S.dlt1=k;dlpaint()};
ACT.dlset=function(){S.q='download';go('settings')};ACT.dlgo=function(h){S.dlf='all';go('downloads/'+h)};
ACT.dlmove=function(k){k=k.split(':');dldo('move',{hash:k[1],to:k[0]})};
/* хеш или хеш:файл. Без файла — первый непросмотренный из выбранных */
ACT.dlplay=function(k){var h=k.slice(0,40),id=+k.slice(41),r=dlby(h);if(!r)return;if(id){marks(h);return play(id,dltor(r))}
marks(h).then(function(){var l,f;r=dlby(h);if(!S.page||!r)return;l=r.files.filter(playable).sort(function(a,z){return a.id-z.id});f=l.filter(function(f){return S.seen.indexOf(f.id)<0})[0]||l[0];if(f)play(f.id,dltor(r))})};
ACT.dloff=function(k){k=k.split(':');dloff(k[0],+k[1])};
ACT.dlno=function(){S.sure='';S.warn=null;dlpaint()};ACT.dlcancel=function(){dlleave();dlpaint()};
ACT.dlmark=function(v){S.nw.files.forEach(function(f){S.nw.off[f.id]=!v});dlnums()};
ACT.dladd=function(all){var n=S.nw,o=n.link?{link:n.link}:{hash:n.hash};if(!all)o.files=n.files.filter(function(f){return !n.off[f.id]}).map(function(f){return f.id});n.busy=true;dlpaint();(n.link?Promise.resolve():tor('get',{hash:n.hash}).catch(function(){return dlagain(n)})).then(function(){return dldo('add',o)}).then(function(d){n.busy=false;if(d&&S.nw===n){S.nw=null;S.dlf='all'}dlpaint();return dlinfo()})};
