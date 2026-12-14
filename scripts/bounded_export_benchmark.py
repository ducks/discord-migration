"""Scale real HTTP discovery/export with generated archived threads and bounded pages."""
import argparse
import copy
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import threading
from urllib.parse import parse_qs,urlparse
from benchmark import measured

ROOT=Path(__file__).resolve().parents[1]
EPOCH=datetime(2024,1,1,tzinfo=timezone.utc)

def server_for(count):
    fixture=json.loads((ROOT/'fixtures/discord/guild.json').read_text())
    parent=copy.deepcopy(fixture['channels'][0])
    parent.update(id='10',type=15)
    thread=copy.deepcopy(fixture['threads'][0])
    message=copy.deepcopy(fixture['messages'][0])
    class Handler(BaseHTTPRequestHandler):
        def log_message(self,*args):
            pass
        def do_GET(self):
            self.server.requests+=1
            if self.headers.get('Authorization')!='Bot mock-token':
                self.send_error(401)
                return
            url=urlparse(self.path)
            path=url.path.removeprefix('/api/v10')
            query=parse_qs(url.query)
            fixed={'/applications/@me':fixture['application'],'/users/@me':fixture['bot'],
                   '/guilds/1/roles':fixture['roles'],'/guilds/1/members/99':fixture['member'],
                   '/channels/10':parent,'/guilds/1/threads/active':{'threads':[],'members':[],'has_more':False}}
            if path in fixed:
                value=fixed[path]
            elif path=='/channels/10/threads/archived/public':
                before=count
                if 'before' in query:
                    before=int((datetime.fromisoformat(query['before'][0].replace('Z','+00:00'))-EPOCH).total_seconds())
                first=max(0,before-100)
                page=[]
                for i in range(before-1,first-1,-1):
                    item=copy.deepcopy(thread)
                    item.update(id=str(1000000+i),parent_id='10',type=11,name=f'Thread {i}')
                    item['thread_metadata'].update(archived=True,archive_timestamp=(EPOCH+timedelta(seconds=i)).isoformat())
                    page.append(item)
                value={'threads':page,'members':[],'has_more':first>0}
            elif path.startswith('/channels/') and path.endswith('/messages'):
                identifier=path.split('/')[2]
                i=int(identifier)-1000000
                if not 0<=i<count:
                    self.send_error(404)
                    return
                item=copy.deepcopy(message)
                item.update(id=str(2000000+i),channel_id=identifier,message_reference=None,content=f'Synthetic message {i}',embeds=[],attachments=[])
                item['author'].update(id=str(3000000+i),username=f'author_{i}')
                item['attachments']=[{'id':str(4000000+i),'filename':'synthetic.txt','size':0,'url':f'http://127.0.0.1:{self.server.server_port}/attachments/{i}','content_type':'text/plain'}]
                value=[] if 'before' in query else [item]
            else:
                self.send_error(404)
                return
            data=json.dumps(value).encode()
            self.send_response(200)
            self.send_header('Content-Type','application/json')
            self.send_header('Content-Length',str(len(data)))
            self.end_headers()
            self.wfile.write(data)
    server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
    server.requests=0
    return server

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--volumes',default='1000,10000,100000')
    args=parser.parse_args()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    results=[]
    for count in map(int,args.volumes.split(',')):
        output=args.output/str(count)
        output.mkdir()
        scope=output/'scope.toml'
        scope.write_text('guild_id="1"\nchannel_ids=["10"]\n')
        server=server_for(count)
        worker=threading.Thread(target=server.serve_forever,daemon=True)
        worker.start()
        try:
            result=measured([ROOT/'target/release/discord-migration','export','--scope',scope,'--archive',output/'archive','--metadata-only','--mock-api',f'http://127.0.0.1:{server.server_port}/api/v10'],output,'export',3600)
        finally:
            server.shutdown()
            server.server_close()
            worker.join()
        result.update(records_per_family=count,http_requests=server.requests)
        results.append(result)
        (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
        print(json.dumps(result),flush=True)
        if result['exit_code']:
            raise RuntimeError('HTTP export qualification failed; inspect export.stderr')
