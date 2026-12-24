"""Runs inside the guest. No host credential is passed."""
import json,subprocess,sys,os,pathlib,tempfile
cfg=json.load(sys.stdin)
tool,model,prompt=cfg['tool'],cfg['model'],cfg['prompt']
env=dict(os.environ,PATH='/opt/cli/bin:/usr/bin:/bin',TERM='dumb',NO_COLOR='1',DISABLE_TELEMETRY='1',DISABLE_AUTOUPDATER='1')
base='http://127.0.0.1:18080/'+cfg['token']
with tempfile.TemporaryDirectory() as td:
    tmp=pathlib.Path(td)
    env.update(HOME=td,XDG_STATE_HOME=td+'/state',XDG_CONFIG_HOME=td+'/config',XDG_DATA_HOME=td+'/data',XDG_CACHE_HOME=td+'/cache')
    if tool=='Claude Code':
        env.update(ANTHROPIC_BASE_URL=base,ANTHROPIC_API_KEY='sk-ant-local',CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC='1',
                   CLAUDE_CONFIG_DIR='/data/state/freehand-claude')
        if cfg['cache_ttl']=='off':env['DISABLE_PROMPT_CACHING']='1'
        else:env['CLAUDE_CODE_PROMPT_CACHE_TTL']=cfg['cache_ttl']
        cmd=['claude','--bare','--model',model,'--strict-mcp-config','--tools','Bash,Read,Write,Edit,Glob,Grep',
             '--allowedTools','Bash,Read,Write,Edit,Glob,Grep','--prompt-suggestions','false',
             '--output-format','json']
        if cfg.get('fork_from'):
            cmd+=['--resume',cfg['fork_from'],'--fork-session','--session-id',cfg['sid']]
        else:
            cmd+=['--session-id',cfg['sid']]
        run=subprocess.run(cmd,cwd='/data/project',env=env,input=prompt.encode(),stdout=subprocess.PIPE)
        try:
            result=json.loads(run.stdout)
            if run.returncode or result.get('is_error') or result['session_id']!=cfg['sid'] or not result['result'].strip():
                raise ValueError()
        except (KeyError,AttributeError,ValueError,TypeError):
            sys.exit('Claude Code did not finish this turn. Check the model and credentials. Use a new chat if the native history is unavailable.')
        print(result['result'])
        sys.exit(0)
    elif tool=='Codex':
        env.update(OPENAI_API_KEY='local',CODEX_HOME=td)
        cmd=['codex','exec','--ephemeral','--skip-git-repo-check','--ignore-user-config','--model',model,
             '-c','model_provider="relay"','-c','model_providers.relay.name="FreeHand"',
             '-c','model_providers.relay.base_url="'+base+'/v1"','-c','model_providers.relay.wire_api="responses"',
             '-c','model_providers.relay.env_key="OPENAI_API_KEY"','-c','web_search="disabled"','--sandbox','workspace-write','--',prompt]
    elif tool=='OpenCode':
        provider={'name':'FreeHand','env':['RELAY_KEY'],'package':'@opencode/ai/providers/openai-compatible','settings':{'baseURL':base+'/v1'},'models':{model:{'name':model}}}
        settings={'providers':{'relay':provider},'permissions':[{'action':'shell','resource':'*','effect':'allow'}]}
        path=tmp/'config/opencode'
        path.mkdir(parents=True)
        (path/'opencode.json').write_text(json.dumps(settings))
        env.update(RELAY_KEY='local',OPENCODE_DISABLE_AUTOUPDATE='1',OPENCODE_DISABLE_MODELS_FETCH='1')
        cmd=['opencode','--standalone','run','-m','relay/'+model,'--',prompt]
    elif tool=='AWS CLI':
        env.update(AWS_EC2_METADATA_DISABLED='true',AWS_MAX_ATTEMPTS='1')
        cmd=['aws','bedrock-runtime','converse','--no-sign-request','--region','us-east-1','--endpoint-url',base,
             '--model-id',model,'--messages',json.dumps([{'role':'user','content':[{'text':prompt}]}]),
             '--inference-config','maxTokens=4096','--output','text','--query','output.message.content[0].text']
    else:sys.exit(2)
    sys.exit(subprocess.call(cmd,cwd='/data/project',env=env,stdin=subprocess.DEVNULL))


