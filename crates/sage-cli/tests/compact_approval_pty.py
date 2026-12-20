"""Offline screen test. Usage: python3 -m pip install pyte; python3 compact_approval_pty.py <sage>.

Optional second argument: directory for plaintext snapshots of the real PTY. The fixture
executable named powershell only writes a marker; it never interprets the test command.
"""
import codecs
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

import pyte

COMMAND = "powershell -NoProfile -Command '" + "\n".join(
    [f"Get-FixtureOnly -Record {i:03d} -DebugLabel OFFLINE-ROW-{i:03d}" for i in range(14)]
    + ["Get-FixtureOnly -DebugLabel FINAL-SENTINEL"]) + "'"

class Fixture(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        messages = json.loads(self.rfile.read(int(self.headers['content-length'])))['messages']
        if any(m['role'] == 'tool' for m in messages):
            message, finish = {'role':'assistant','content':'Finished the fixture.'}, 'stop'
        else:
            message = {'role':'assistant','tool_calls':[{'id':'one', 'type':'function','function':{
                'name':'shell','arguments':json.dumps({'cmd':COMMAND})}}]}
            finish = 'tool_calls'
        body = json.dumps({'choices':[{'message':message,'finish_reason':finish}]}).encode()
        self.send_response(200); self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(body))); self.end_headers(); self.wfile.write(body)
    def log_message(self,*args): pass

class Chat:
    def __init__(self, binary, root, port, cols, rows):
        self.master, self.slave = pty.openpty()
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0))
        self.screen = pyte.Screen(cols, rows)
        self.screen.write_process_input = lambda data: self.send(data.encode())
        self.stream, self.decoder = pyte.Stream(self.screen), codecs.getincrementaldecoder('utf-8')('replace')
        home = root/'state'; home.mkdir()
        (home/'config.json').write_text(json.dumps({'provider':'custom','custom':{
            'base_url':f'http://127.0.0.1:{port}/v1','models':['fixture']}}))
        self.proc = subprocess.Popen([binary,'chat','--ask','--mode','default',
            'Check the fixture.'],cwd=root,stdin=self.slave,stdout=self.slave,stderr=self.slave,
            start_new_session=True,env={**os.environ,'TERM':'xterm-256color','SAGE_HOME':str(home),
                'PATH':str(root)+os.pathsep+os.environ['PATH'],'NO_PROXY':'127.0.0.1','no_proxy':'127.0.0.1'})
    def send(self,data): os.write(self.master,data)
    def pump(self):
        if select.select([self.master],[],[],0.04)[0]:
            data = os.read(self.master,65536)
            self.stream.feed(self.decoder.decode(data))
    def text(self): return '\n'.join(s.rstrip() for s in self.screen.display)
    def until(self, text):
        end=time.monotonic()+14
        while text not in self.text() and time.monotonic()<end:
            self.pump()
        assert text in self.text(),(text,self.text())
    def settle(self):
        end=time.monotonic()+0.18
        while time.monotonic()<end: self.pump()
    def close(self):
        self.proc.terminate(); self.proc.wait(timeout=5); os.close(self.master); os.close(self.slave)

def main():
    binary=str(Path(sys.argv[1]).resolve()); snaps=Path(sys.argv[2]) if len(sys.argv)>2 else None
    if snaps: snaps.mkdir(parents=True,exist_ok=True)
    with http.server.ThreadingHTTPServer(('127.0.0.1',0),Fixture) as server:
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever,daemon=True).start()
        for cols,rows in [(48,16),(80,24),(120,40)]:
            for approve in (False,True):
                with tempfile.TemporaryDirectory() as temp:
                    root=Path(temp); stub=root/'powershell'
                    stub.write_text('#!/bin/sh\nprintf "stub ran\\n" > .approval-marker\nprintf "fixture output\\n"\n')
                    stub.chmod(0o755)
                    chat=Chat(binary,root,server.server_port,cols,rows)
                    def save(label):
                        if snaps and approve: (snaps/f'{cols}-{label}.txt').write_text(chat.text())
                    try:
                        chat.until('Ctrl+O inspect'); chat.settle()
                        assert 'shell · powershell' in chat.text().lower()
                        assert 'May change the workspace' in chat.text()
                        assert 'OFFLINE-ROW' not in chat.text() and '-NoProfile' not in chat.text()
                        assert 'F5 allow' in chat.text() and 'F6 deny' in chat.text()
                        save('pending')
                        chat.send(b'\r'); chat.settle() # Enter must never approve.
                        assert not (root/'.approval-marker').exists() and 'Ctrl+O inspect' in chat.text()
                        chat.send(b'/sta'); chat.until('/sta')
                        chat.send(b'\r'); chat.until('version'); chat.settle()
                        assert not (root/'.approval-marker').exists() and 'Ctrl+O inspect' in chat.text()
                        chat.send(b'draft'); chat.until('draft')
                        chat.send(b'\x0f'); chat.until('Ctrl+O close'); chat.until('-NoProfile')
                        save('inspected')
                        for _ in range(70):
                            if 'FINAL-SENTINEL' in chat.text(): break
                            chat.send(b'\x1b[6~'); chat.settle()
                        assert 'FINAL-SENTINEL' in chat.text(),chat.text()
                        chat.send(b'\x0f'); chat.until('Ctrl+O inspect'); chat.settle()
                        assert 'FINAL-SENTINEL' not in chat.text() and 'draft' in chat.text()
                        chat.send(b'\x1b[15~' if approve else b'\x1b[17~')
                        chat.until('Finished the fixture.'); chat.settle()
                        assert (root/'.approval-marker').exists() == approve
                        outcome='1 approved' if approve else '1 denied'
                        assert outcome in chat.text(),chat.text()
                        assert 'OFFLINE-ROW' not in chat.text() and '-NoProfile' not in chat.text()
                        assert 'F5 allow' not in chat.text()
                        assert 'draft' in chat.text(); save('completed')
                        for cycle in range(2):
                            chat.send(b'\x0f'); chat.until('▾'); chat.settle()
                            if cycle==0:
                                for _ in range(100):
                                    if 'FINAL-SENTINEL' in chat.text(): break
                                    chat.send(b'\x1b[6~'); chat.settle()
                                assert 'FINAL-SENTINEL' in chat.text(),chat.text()
                            chat.send(b'\x0f'); chat.until('▸'); chat.settle()
                            assert 'FINAL-SENTINEL' not in chat.text()
                            assert chat.text().count(outcome)==1
                        print(f'{cols}x{rows} {"allow" if approve else "deny"}: PASS',flush=True)
                    finally: chat.close()
        server.shutdown()

if __name__=='__main__': main()
