"""Run separate Rails processes with growing sources and unrelated target history."""
import argparse
import json
import secrets
import subprocess
from pathlib import Path
from bounded_benchmark import generate
ROOT=Path(__file__).resolve().parents[1]

if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--volumes',default='100,1000,10000')
    parser.add_argument('--destinations',default='topics,chat')
    parser.add_argument('--agent',default='discord-migration-test')
    args=parser.parse_args()
    args.output=args.output.resolve()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    dv=Path.home()/'discourse/dv/dv'
    remote='/tmp/'+args.output.name
    def run(*command,log=None):
        if log:
            with log.open('w') as file:
                subprocess.run(list(map(str,command)),cwd=ROOT,stdout=file,stderr=subprocess.STDOUT,check=True)
        else:
            return subprocess.check_output(list(map(str,command)),cwd=ROOT,text=True)
    def target(*command,**kwargs):
        return run(dv,'run','--name',args.agent,'--',*command,**kwargs)
    target('mkdir','-p',remote)
    run(dv,'copy',ROOT/'importer',args.agent+':'+remote+'/importer')
    target('pg_dump','--no-owner','--no-privileges','-Fc','-f',remote+'/baseline.dump','discourse_test')
    results=[]
    for count in map(int,args.volumes.split(',')):
        folder=args.output/str(count)
        folder.mkdir()
        archive=folder/'archive.json'
        generate(archive,count)
        for destination in args.destinations.split(','):
            bundle=folder/destination
            run(ROOT/'target/release/examples/bounded_target_fixture',archive,bundle,destination)
            remote_bundle=f'{remote}/{count}-{destination}'
            run(dv,'copy',bundle,args.agent+':'+remote_bundle)
            database='discord_migration_scale_'+secrets.token_hex(6)
            target('createdb',database)
            try:
                target('pg_restore','--exit-on-error','--no-owner','--no-privileges','-d',database,remote+'/baseline.dump')
                for stage in ('seed','apply','verify','retry'):
                    log=folder/f'{destination}-{stage}.log'
                    target('env','RAILS_ENV=test','RAILS_DB='+database,'LOAD_PLUGINS=1',
                           'DISCORD_MIGRATION_SQLITE_LIB=/tmp/discord-index-gems/gems/sqlite3-2.9.6-x86_64-linux-gnu/lib',
                           'DISCORD_SCALE_STAGE='+stage,'DISCORD_SCALE_EXISTING='+str(count*10),
                           'DISCORD_SCALE_BUNDLE='+remote_bundle,'DISCORD_SCALE_REPORT='+remote_bundle+'-'+stage+'.json',
                           'bundle','exec','rails','runner',remote+'/importer/scale_runner.rb',log=log)
                    result=json.loads(log.read_text().splitlines()[-1])
                    if stage != 'seed':
                        result['existing_target_posts']=count*10
                        results.append(result)
                        (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
                        print(json.dumps(result),flush=True)
            finally:
                target('dropdb',database)
