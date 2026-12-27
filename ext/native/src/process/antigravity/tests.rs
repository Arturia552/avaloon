use super::*;

mod native_loop;
mod options_usage;
mod session_mcp;
mod watchdog_control;

const ORIGINAL: &str = "283efe9a-38da-4fa6-91df-caf472044b13";

fn scripted(steps: &[Value]) -> Config {
    let mut cmd = Command::new("node");
    cmd.args(["-e", r#"
            const assert = require('node:assert/strict');
            assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
            const steps = JSON.parse(process.argv[1]);
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                assert.ok(steps.length > 0, `unexpected ${method}`);
                const [expected, fields, result, update, promptChecks] = steps.shift();
                assert.equal(method, expected);
                for (const [key, value] of Object.entries(fields)) assert.deepEqual(params[key], value);
                if (promptChecks) {
                    const text = (params.prompt || []).map(b => b.text || '').join('\n');
                    for (const needle of promptChecks) assert.ok(text.includes(needle), `missing ${needle} in ${text}`);
                }
                if (update) send({method:'session/update', params:{sessionId:params.sessionId, update}});
                else if (method === 'session/prompt') {
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{
                        sessionUpdate:'agent_message_chunk', content:{type:'text',text:'ok'}
                    }}});
                }
                if (result === null) send({id, error:{code:-32601,message:'unavailable'}});
                else send({id, result});
            }).on('close', () => assert.equal(steps.length, 0));
        "#]).arg(serde_json::to_string(steps).expect("valid ACP test steps"));
    Config::from_command(Path::new("."), cmd)
}

fn acp_server(body: &str) -> Config {
    let script = r#"
        const assert = require('node:assert/strict');
        assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.5.31' },
            agentCapabilities: {
                sessionCapabilities: { close: {} },
                promptCapabilities: { image: true }
            }
        };
        let state = {};
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new') return send({id, result: {sessionId: '283efe9a-38da-4fa6-91df-caf472044b13'}});
            if (method === 'session/close') return send({id, result: {}});
            BODY
        });
    "#
    .replace("BODY", body);
    let mut cmd = Command::new("node");
    cmd.args(["-e", &script]);
    Config::from_command(Path::new("."), cmd)
}
