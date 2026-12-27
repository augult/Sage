"""Windows ConPTY smoke for the real 'sage chat' entry. pip install pywinpty pyte.
Only a temporary Sage home and a deterministic loopback HTTP fixture are used."""
from pathlib import Path
import http.server, json, os, sys, tempfile, threading, time
from winpty import PtyProcess
import pyte

class Fixture(http.server.BaseHTTPRequestHandler):
    requests_seen = 0
    def do_POST(self):
        Fixture.requests_seen += 1
        data = json.loads(self.rfile.read(int(self.headers['content-length'])))
        messages=data['messages']
        last=next(i for i in reversed(range(len(messages))) if messages[i]['role']=='user')
        used=any(m['role']=='tool' for m in messages[last+1:])
        if 'approval-' in str(messages[last]['content']) and not used:
            reply={'role':'assistant','tool_calls':[{'id':'fixture-write','type':'function','function':{'name':'write',
                'arguments':json.dumps({'path':'approved.txt','content':'fixture only'})}}]}
            reason='tool_calls'
        elif 'tool-check' in str(messages[last]['content']) and not used:
            reply={'role':'assistant','reasoning_content':'Fixture trace A.','tool_calls':[
                {'id':'fixture-read','type':'function','function':{'name':'read','arguments':json.dumps({'path':'sample.txt'})}}]}
            reason='tool_calls'
        else:
            time.sleep(.65)
            suffix=str(messages[last]['content']); suffix=('-allow' if 'approval-allow' in suffix else '-deny' if 'approval-deny' in suffix else '')
            reply={'role':'assistant','content':'FIXTURE-ANSWER'+suffix,'reasoning_content':'Fixture trace B.'}
            reason='stop'
        body=json.dumps({'choices':[{'message':reply,'finish_reason':reason}]}).encode()
        self.send_response(200);self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(body)));self.end_headers();self.wfile.write(body)
    def log_message(self,*_): pass

class Window:
    def __init__(self, exe, box, cols, port, no_color=False):
        self.cols=cols;self.rows=37; self.lock=threading.Lock()
        env={**os.environ,'SAGE_HOME':str(box/'state'),'NO_PROXY':'127.0.0.1,localhost','TERM':'xterm-256color'}
        env.pop('NO_COLOR',None)
        if no_color: env['NO_COLOR']='1'
        self.p=PtyProcess.spawn([str(exe),'chat','--ask','-p','custom','-m','fixture'],cwd=str(box),
                                env=env,dimensions=(self.rows,cols))
        self.screen=pyte.Screen(cols,self.rows);self.parser=pyte.Stream(self.screen)
        def read():
            try:
                while True:
                    data=self.p.read(65536)
                    with self.lock: self.parser.feed(data)
            except (EOFError,OSError): pass
        self.reader=threading.Thread(target=read,daemon=True); self.reader.start()
    def grid(self):
        with self.lock: return list(self.screen.display)
    def wait(self, fn, label):
        stop=time.monotonic()+9
        while time.monotonic()<stop:
            grid=self.grid()
            if fn(grid):return grid
            time.sleep(.025)
        raise AssertionError(f'{label}: '+ '\n'.join(self.grid()))
    def has(self,s):return self.wait(lambda g:any(s in r for r in g),s)
    def send(self,s):self.p.write(s)
    def cmd(self,s):self.send('\x1b[200~'+s+'\x1b[201~');time.sleep(.11);self.send('\r')
    def key(self,name):self.send({'F2':'\x1bOQ','Down':'\x1b[B','Left':'\x1b[D','Right':'\x1b[C','Esc':'\x1b','Clear':'\x15'}[name])
    def close(self):
        self.p.close(force=True);self.reader.join(1)
def main():
    exe=Path(sys.argv[1]).resolve(); srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),Fixture)
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    try:
        for cols in (104,42):
            with tempfile.TemporaryDirectory() as whole:
                box=Path(whole); state=box/'state';state.mkdir();(box/'sample.txt').write_text('small local fixture')
                (state/'config.json').write_text(json.dumps({'provider':'custom','custom':{'base_url':f'http://127.0.0.1:{srv.server_port}/v1','models':['fixture']}}))
                start=Fixture.requests_seen;w=Window(exe,box,cols,srv.server_port)
                try:
                    w.has('sage ');w.cmd('/cd');w.has('folder');w.cmd('/effort');w.has('effort')
                    w.cmd('/help');w.has('Full help');w.has('/sessions')
                    assert not any('Click a tool' in r for r in w.grid())
                    w.key('F2');w.has('Quick help');w.key('F2');w.has('Full help')
                    w.send('/');w.has('←→')
                    w.wait(lambda g:any('/help' in r and '/new' in r for r in g), 'horizontal strip')
                    w.key('Right');grid=w.has('start a new session')
                    row=next(i for i,r in enumerate(grid) if '/help' in r and '/new' in r)
                    assert 'start a' in grid[row+1] and any('browse' in r for r in grid[row+2:]), grid
                    w.key('Left');w.has('commands and keys')
                    w.key('Down');w.has('start a new session')
                    # A batch of characters can arrive as paste on ConPTY. Wait for the
                    # actual composer, then explicitly open the filtered menu (Tab).
                    # The quick-help transcript also contains this description, so require
                    # the command-strip footer on the adjacent row before pressing Enter.
                    w.send('ses');w.wait(lambda g:any(r.strip() in ('> /ses', '\u276f /ses') for r in g),'filtered composer')
                    w.send('\t')
                    w.wait(lambda g:any('/sessions' in g[i] and 'list recent sessions' in g[i+1]
                        and any('Enter' in r and 'Esc' in r for r in g[i+2:i+4])
                        for i in range(len(g)-2)), 'filtered command strip')
                    w.send('\r');w.has('no sessions yet')
                    w.send('/');w.has('←→');w.key('Esc')
                    w.wait(lambda g:not any('←→' in r for r in g) and any(r.strip() in ('> /', '\u276f /') for r in g), 'dismiss keeps draft')
                    w.key('Clear');time.sleep(.1)
                    assert Fixture.requests_seen==start,'a local control contacted the model fixture'
                    w.cmd('tool-check');w.has('thinking \u00b7');w.send('preserved draft');w.has('FIXTURE-ANSWER')
                    assert any('preserved draft' in r for r in w.grid()),w.grid()
                    w.has('1 tool')
                    assert not any('sample.txt' in r for r in w.grid()),w.grid()
                    w.key('F2');w.has('sample.txt');w.key('F2')
                    w.wait(lambda g:not any('sample.txt' in r for r in g),'folded tool list')
                    w.key('Clear');w.cmd('/sessions');w.has('Today');w.key('Esc');w.has('FIXTURE-ANSWER')
                    if cols==104:
                        out=box/'approved.txt'
                        for action,key in [('deny','\x1b[17~'),('allow','\x1b[15~')]:
                            w.cmd('approval-'+action)
                            w.has('F5');w.has('F6')
                            w.send('\r');time.sleep(.4);w.has('F6')
                            assert not out.exists(),'Enter approved a write'
                            old=Fixture.requests_seen;w.send(key)
                            w.wait(lambda g:not any('F6' in r and 'deny' in r for r in g),'approval closed')
                            w.wait(lambda g:Fixture.requests_seen>old and any(('FIXTURE-ANSWER-'+action) in r for r in g),'fixture resumed')
                            if action=='deny':assert not out.exists(),'F6 allowed a write'
                            else:assert out.read_text()=='fixture only','F5 did not allow fixture write'
                        print('Enter is inert on approval; F6 denied / F5 allowed a disposable local write.',flush=True)
                    print(f'{cols} cols: real help toggle; horizontal command strip; draft while streaming; tool list; sessions; no provider for commands',flush=True)
                finally:w.close()
    finally:srv.shutdown();srv.server_close()
if __name__=='__main__':main()
