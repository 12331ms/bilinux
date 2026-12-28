# 无画面实验：mpv(vo=null,ao=null) 播直播流，每 0.5s 重写滚动窗口 ASS 并 sub-reload，
# 每 20ms 采样 sub-text，统计 "本应有字幕却为空" 的采样比例和 time-pos 行为
import json, socket, subprocess, time, sys, os
import tempfile; _D=tempfile.mkdtemp(prefix='bilinux-probe-'); SOCK=_D+'/mpv.sock'; ASS=_D+'/live.ass'
HDR="[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: D,sans,48,&H00FFFFFF,&H00FFFFFF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,7,0,0,0,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n"
def ts(t): t=max(t,0); return f"{int(t//3600)}:{int(t%3600//60):02d}:{t%60:05.2f}"
open(ASS,'w').write(HDR)
url=subprocess.check_output([os.path.expanduser('~/.local/bin/yt-dlp'),'-g','-f','ultra_high_res-4','https://live.bilibili.com/23929781'],text=True).split()[0]
p=subprocess.Popen(['mpv','--no-config','--vo=null','--ao=null',f'--input-ipc-server={SOCK}','--sub-file='+ASS,'--http-header-fields=Referer: https://live.bilibili.com/',url],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
for _ in range(100):
    if os.path.exists(SOCK): break
    time.sleep(.1)
s=socket.socket(socket.AF_UNIX); s.connect(SOCK); f=s.makefile('r'); rid=0
def cmd(*a):
    global rid; rid+=1; s.sendall((json.dumps({'command':list(a),'request_id':rid})+'\n').encode())
    while True:
        m=json.loads(f.readline())
        if m.get('request_id')==rid: return m.get('data')
while cmd('get_property','time-pos') is None: time.sleep(.1)
print('first time-pos', cmd('get_property','time-pos'))
events=[]  # (start,end) 连续覆盖：每 0.25s 一条 2s 长的事件 → 理论上永不为空
last_reload=0; t_end=time.time()+20; samples=empty=0; seq=0; tp_prev=None; jumps=0; tps=[]
while time.time()<t_end:
    tp=cmd('get_property','time-pos'); tps.append(tp)
    if tp_prev is not None and (tp<tp_prev or tp-tp_prev>1): jumps+=1
    tp_prev=tp
    if time.time()-last_reload>=0.5:
        # 新事件从 tp+0.6 起（领先量 > reload 间隔），窗口只保留未结束的
        while not events or events[-1][0] < tp+2.0:
            st=events[-1][0]+0.25 if events else tp+0.6; events.append((st,st+2.0,seq)); seq+=1
        events=[e for e in events if e[1]>tp]
        open(ASS+'.tmp','w').write(HDR+''.join(f"Dialogue: 0,{ts(a)},{ts(b)},D,,0,0,0,,{{\\move(1920,{100+n%10*60},-400,{100+n%10*60})}}dm{n}\n" for a,b,n in events))
        os.replace(ASS+'.tmp',ASS); t0=time.perf_counter(); cmd('sub-reload'); rl=(time.perf_counter()-t0)*1000; last_reload=time.time()
    if tp > tps[0]+1.0:   # 首批事件生效后才计数
        samples+=1; empty+= not cmd('get_property','sub-text')
    time.sleep(.02)
print(f'samples={samples} empty={empty} ({100*empty/max(samples,1):.1f}%)  last sub-reload ipc {rl:.1f}ms  time-pos jumps={jumps}  tp {tps[0]:.2f}->{tps[-1]:.2f} over 20s wall')
cpu=open(f'/proc/{p.pid}/stat').read().split(); print('mpv cpu-seconds', (int(cpu[13])+int(cpu[14]))/os.sysconf('SC_CLK_TCK'))
p.terminate()
