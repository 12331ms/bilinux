# 纯标准库 + requests：WBI 签名 -> getDanmuInfo -> wss 握手 -> protover 2(zlib) 收 DANMU_MSG
import requests, hashlib, time, urllib.parse, json, ssl, socket, os, base64, struct, zlib, sys
UA={'User-Agent':'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/154 Safari/537.36','Referer':'https://live.bilibili.com/'}
s=requests.Session(); s.headers.update(UA); s.get('https://www.bilibili.com/')
TAB=[46,47,18,2,53,8,23,32,15,50,10,31,58,3,45,35,27,43,5,49,33,9,42,19,29,28,14,39,12,38,41,13,37,48,7,16,24,55,40,61,26,17,0,1,60,51,30,4,22,25,54,21,56,59,6,63,57,62,11,36,20,34,44,52]
nav=s.get('https://api.bilibili.com/x/web-interface/nav').json()['data']['wbi_img']
raw=''.join(u.rsplit('/',1)[1].split('.')[0] for u in (nav['img_url'],nav['sub_url']))
mk=''.join(raw[i] for i in TAB)[:32]
def wbi(p):
    p=dict(p,wts=int(time.time())); q=urllib.parse.urlencode(sorted(p.items()))
    p['w_rid']=hashlib.md5((q+mk).encode()).hexdigest(); return p
RID=int(sys.argv[1]); 
r=s.get('https://api.live.bilibili.com/xlive/web-room/v1/index/getDanmuInfo',params=wbi({'id':RID,'type':0,'web_location':'444.8'})).json()
print('getDanmuInfo(wbi):',r['code']); d=r['data']; h=d['host_list'][0]; print('host',h['host'],h['wss_port'])
sk=ssl.create_default_context().wrap_socket(socket.create_connection((h['host'],h['wss_port'])),server_hostname=h['host'])
key=base64.b64encode(os.urandom(16)).decode()
sk.sendall(f"GET /sub HTTP/1.1\r\nHost: {h['host']}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: https://live.bilibili.com\r\nUser-Agent: {UA['User-Agent']}\r\n\r\n".encode())
buf=b''
while b'\r\n\r\n' not in buf: buf+=sk.recv(4096)
print(buf.split(b'\r\n')[0].decode()); buf=buf.split(b'\r\n\r\n',1)[1]
def ws_send(payload):  # 客户端帧必须 mask
    m=os.urandom(4); n=len(payload)
    hdr=b'\x82'+(bytes([0x80|n]) if n<126 else b'\xfe'+struct.pack('>H',n))
    sk.sendall(hdr+m+bytes(b^m[i%4] for i,b in enumerate(payload)))
def pkt(op,body): return struct.pack('>IHHII',16+len(body),16,1,op,1)+body
buvid=s.cookies.get('buvid3','')
auth={'uid':0,'roomid':RID,'protover':2,'buvid':buvid,'platform':'web','type':2,'key':d['token']}
ws_send(pkt(7,json.dumps(auth).encode()))
def ws_recv():
    global buf
    def need(n):
        global buf
        while len(buf)<n: 
            c=sk.recv(65536)
            if not c: raise EOFError
            buf+=c
    need(2); op=buf[0]&0xf; n=buf[1]&0x7f; o=2
    if n==126: need(4); n=struct.unpack('>H',buf[2:4])[0]; o=4
    elif n==127: need(10); n=struct.unpack('>Q',buf[2:10])[0]; o=10
    need(o+n); p=buf[o:o+n]; buf=buf[o+n:]; return op,p
def parse(data,out):
    while data:
        L,hl,ver,op,_=struct.unpack('>IHHII',data[:16]); body=data[hl:L]; data=data[L:]
        if ver==2: parse(zlib.decompress(body),out)
        elif op==8: out.append(('AUTH_REPLY',body))
        elif op==3: out.append(('POP',struct.unpack('>I',body)[0]))
        elif op==5: out.append(('MSG',json.loads(body)))
sk.settimeout(1); t0=time.time(); last=0; cmds={}; shown=0
while time.time()-t0<int(sys.argv[2]):
    if time.time()-last>25: ws_send(pkt(2,b'')); last=time.time()
    try: op,p=ws_recv()
    except (socket.timeout,TimeoutError): continue
    out=[]; parse(p,out)
    for k,v in out:
        if k!='MSG': print(k,v if k=='POP' else v[:60]); continue
        c=v.get('cmd','?'); cmds[c]=cmds.get(c,0)+1
        if c.startswith('DANMU_MSG') and shown<6:
            i=v['info']; print(f"  DANMU t={i[0][4]} color={i[0][3]:06x} mode={i[0][1]} user={i[2][1]!r} text={i[1]!r}"); shown+=1
print('cmd counts:',json.dumps(cmds,ensure_ascii=False))
