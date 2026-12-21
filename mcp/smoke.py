"""Exercise the shipped binary with no shell, node, npm or project in PATH."""
import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading


def smoke(binary, engine=False, run=False, lifecycle=False):
    binary = Path(binary).resolve(strict=True)
    with tempfile.TemporaryDirectory() as home:
        env = dict(os.environ, PATH=home, NODE_PATH="", NODE_OPTIONS="")
        config_dir = Path(home) / "client"
        for action in ("--connect", "--disconnect"):
            subprocess.run([binary, action, "codex"], cwd=home, check=True, timeout=15,
                           env=dict(env, CODEX_HOME=str(config_dir)), stdout=subprocess.PIPE)
            text = (config_dir / "config.toml").read_text(encoding="utf-8")
            assert ("[mcp_servers.bolt]" in text) == (action == "--connect"), text
        # Check the desktop protocol without contacting a host or reading the user's profiles.
        def remote(op, **fields):
            output = subprocess.check_output([binary, "--remote-client"], text=True, timeout=15,
                                             input=json.dumps(dict(op=op, **fields)), cwd=home,
                                             env=dict(env, HOME=home, USERPROFILE=home))
            return json.loads(output)

        profile = dict(name="test", host="example.invalid", user="bolt", port="22", environment="lab", key="test_key")
        assert remote("profiles") == {"profiles": []}
        assert remote("save", args=profile) == {"profiles": ["test"]}
        assert "error" in remote("restart", profile="test", args={"id": "a" * 64})
        assert remote("forget", profile="test", confirmed=True) == {"profiles": []}
        if not engine:
            env.update(HOME=home, USERPROFILE=home, APPDATA=home, CODEX_HOME=home)
        grants = ["--allow-run"] if run else []
        if lifecycle:
            grants.append("--allow-write")
        with subprocess.Popen([binary, *grants], env=env, cwd=home,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
            timer = threading.Timer(55, child.kill)
            timer.start()
            try:
                def rpc(method, params, number=None):
                    req = dict(jsonrpc="2.0", method=method, params=params)
                    if number is not None:
                        req["id"] = number
                    child.stdin.write(json.dumps(req) + "\n")
                    child.stdin.flush()
                    if number is not None:
                        line = child.stdout.readline()
                        if not line:
                            raise RuntimeError("No MCP reply")
                        response = json.loads(line)
                        assert response.get("id") == number and "result" in response, response
                        return response["result"]

                def call(name, code, number):
                    result = rpc("tools/call", {"name": name, "arguments": {"code": code}}, number)
                    assert not result.get("isError"), result
                    return result["structuredContent"]["result"]

                rpc("initialize", dict(protocolVersion="2025-11-25", capabilities={},
                                       clientInfo=dict(name="bolt-check", version="1")), 1)
                rpc("notifications/initialized", {})
                tools = rpc("tools/list", {}, 2)["tools"]
                assert [tool["name"] for tool in tools] == ["search", "execute"]
                assert "containers.list" in call("search", "() => catalog.map(op => op.name)", 3)
                assert call("execute", "async () => [typeof process, await Promise.resolve(42)]", 4) == ["undefined", 42]
                if engine:
                    assert call("execute", "async () => bolt.system.version()", 5).startswith("bolt ")
                if run:
                    result = call("execute", """async () => bolt.jobs.run({
                        image:'alpine:demo', script:'echo bolt-code-mode'
                    })""", 6)
                    assert result["exitCode"] == 0 and result["stdout"].strip() == "bolt-code-mode", result
                if lifecycle:
                    # A successful handshake alone missed a mismatch between the
                    # packaged client and the Mac guest's offline argument policy.
                    result = call("execute", """async () => bolt.jobs.run({
                        image:'alpine:demo', script:'exit 17'
                    })""", 7)
                    assert result["exitCode"] == 17, result
                    name = "mcp-check-" + secrets.token_hex(6)
                    result = call("execute", """async () => {
                        const name = '%s';
                        await bolt.containers.start({name, image:'alpine:demo', script:'sleep 45'});
                        const find = async () => (await bolt.containers.list()).find(c => c.name === name);
                        const service = await find();
                        if (!service?.id) throw Error('Service missing from native list');
                        await bolt.containers.stop({name, id:service.id});
                        return (await find()) === undefined;
                    }""" % name, 8)
                    assert result is True, result
                child.stdin.close()
                assert child.wait(timeout=10) == 0
            finally:
                timer.cancel()
                if child.poll() is None:
                    child.kill()
    print(f"Standalone MCP handshake, discovery and sandbox passed. Engine={engine}, container={run}, service={lifecycle}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary")
    parser.add_argument("--engine", action="store_true")
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--lifecycle", action="store_true", help="Also start, list and stop a temporary offline service")
    args = parser.parse_args()
    smoke(args.binary, args.engine or args.run or args.lifecycle, args.run or args.lifecycle, args.lifecycle)
