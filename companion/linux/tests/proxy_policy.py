import json
import os
import socket
import subprocess
import sys
import tempfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread

seen = []
room_tools = [{'name': name, 'inputSchema': {'type': 'object'}} for name in [
    'hifi_capabilities', 'hifi_now_playing', 'hifi_queue', 'hifi_control', 'hifi_search',
    'hifi_collections', 'hifi_album', 'hifi_artist', 'hifi_library', 'hifi_favorites',
    'hifi_listen_later', 'hifi_playlist', 'hifi_profiles', 'hifi_listening_history',
    'hifi_music_details', 'hifi_play', 'hifi_play_ref', 'hifi_zone_metadata',
]]
advertised = [*room_tools, *({'name': name} for name in (
    'hifi_devices', 'hifi_music', 'hifi_hqplayer_status', 'hifi_hqplayer_profiles',
    'hifi_hqplayer_set_pipeline', 'hifi_hqplayer_load_profile', 'hifi_hqplayer_output_control',
    'hqp_status', 'hqp_propose',
))]
playing = {'zone_id': 'roon:a', 'state': 'playing', 'title': 'Solar', 'artist': 'Miles Davis'}
queue = {'zone_id': 'roon:a', 'items': [{'title': 'Blue in Green', 'artist': 'Bill Evans'}]}


def guard_read(rpc):
    """The gate's own room checks: a basic now-playing read and a default queue read."""
    params = rpc['params']
    return rpc['method'] == 'tools/call' and (
        params['arguments'] == {'zone_id': 'roon:a'} and params['name'] == 'hifi_now_playing'
        or params['arguments'] == {'action': 'read', 'zone_id': 'roon:a'} and params['name'] == 'hifi_queue')


class Bridge(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        rpc = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        seen.append((self.headers, rpc))
        if rpc['method'] == 'tools/list':
            result = {'tools': advertised}
        elif guard_read(rpc):
            data = playing if rpc['params']['name'] == 'hifi_now_playing' else queue
            result = {'structuredContent': {'outcome': 'ok', 'data': data}}
        else:
            params = rpc['params']
            name, args = params['name'], params['arguments']
            if name in ('hifi_play', 'hifi_play_ref') and args.get('action') == 'queue':
                queue['items'].append({'title': 'So What', 'artist': 'Miles Davis'})
            result = {'structuredContent': {'outcome': 'accepted', 'data': {'message': 'forwarded'}}}
        data = json.dumps({'jsonrpc': '2.0', 'id': rpc['id'], 'result': result}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


with HTTPServer(('127.0.0.1', 0), Bridge) as server:
    Thread(target=server.serve_forever, daemon=True).start()
    origin = f'http://127.0.0.1:{server.server_port}'
    for mode in ['interview', 'question', 'preview', 'background', 'interactive']:
        with subprocess.Popen([sys.argv[1], '--mcp-proxy', origin + '/mcp', 'roon:a', mode],
                              env=dict(os.environ, HIPHIDJ_UHC_MCP_TOKEN='uhc_controller=test:csrf'),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
            queue['items'] = [{'title': 'Blue in Green', 'artist': 'Bill Evans'}]
            try:
                def request(method, params):
                    print(json.dumps(dict(jsonrpc='2.0', id=1, method=method, params=params)),
                          file=child.stdin, flush=True)
                    return json.loads(child.stdout.readline())

                def denied(tool, /, **arguments):
                    before = len(seen)
                    reply = request('tools/call', {'name': tool, 'arguments': arguments})
                    assert 'error' in reply, (mode, tool, arguments, reply)
                    assert len(seen) == before, (mode, tool, arguments)

                def forwarded(tool, *, expected=None, write=False, **arguments):
                    before = len(seen)
                    reply = request('tools/call', {'name': tool, 'arguments': arguments,
                                                  '_meta': {'from_caller': 'must not forward'}})
                    assert 'structuredContent' in reply['result'], (mode, tool, arguments, reply)
                    calls = seen[before:]
                    # Every playback write is checked before it is sent and read back afterward.
                    assert len(calls) == (5 if write else 1), (mode, tool, len(calls))
                    index = 2 if write else 0
                    headers, upstream = calls[index]
                    assert all(guard_read(rpc) for _, rpc in calls[:index] + calls[index + 1:])
                    assert headers['Mcp-Name'] == upstream['params']['name'] == tool
                    assert upstream['params']['arguments'] == dict(
                        arguments if expected is None else expected, zone_id='roon:a')
                    assert 'from_caller' not in upstream['params']['_meta']

                assert request('initialize', {'protocolVersion': '2025-06-18'})['result']['protocolVersion'] == '2025-06-18'
                print(json.dumps(dict(jsonrpc='2.0', method='notifications/initialized')),
                      file=child.stdin, flush=True)
                assert request('ping', {})['result'] == {}
                discovered = request('server/discover', {})['result']
                assert discovered['supportedVersions'] == ['2026-07-28']
                assert discovered['capabilities'] == {'tools': {}}
                before = len(seen)
                listing = request('tools/list', {})['result']
                assert listing['resultType'] == 'complete' and listing['cacheScope'] == 'private' and not listing['ttlMs']
                listed = listing['tools']
                if mode == 'interview':
                    assert not listed
                    denied('hifi_capabilities')
                    denied('hifi_zone_metadata', action='read')
                    denied('hifi_play_ref', action='queue', ref='opaque')
                    assert len(seen) == before
                    continue
                if mode in ('question', 'preview', 'background'):
                    assert listed == [tool for tool in room_tools
                                      if tool['name'] not in ('hifi_play', 'hifi_play_ref')]
                else:
                    assert listed == room_tools
                assert seen[-1][0]['Mcp-Method'] == 'tools/list'
                assert seen[-1][0]['Mcp-Name'] is None

                denied('hifi_music', action='capabilities')
                denied('hifi_devices', action='list')
                denied('hifi_capabilities', zone_id='roon:b')
                denied('hifi_zone_metadata', action='read', zone_id='roon:b')
                denied('hifi_zone_metadata', action='replace', metadata={'equipment': 'amp'})
                denied('hifi_zone_metadata', action='replace', metadata={})
                denied('hifi_zone_metadata')
                denied('hifi_now_playing', zone_id=None)
                denied('hifi_play_ref', action='queue', ref='opaque', args_json='{"action":"play"}')
                denied('hifi_play_ref', action='queue', ref='opaque', zone_id='roon:b')
                for action in ('transfer', 'copy', 'swap'):
                    denied('hifi_queue', action=action, target_zone_id='roon:a')
                    denied('hifi_queue', action=action, target_zone_id='roon:b',
                           queue_ref='queue', queue_revision='revision')
                denied('hifi_queue', action='read', target_zone_id='roon:b')
                denied('hifi_playlist', action='preview_smart_update',
                       change={'folder': {'target_zone_ids': ['roon:a', 'roon:b']}})
                for action in ('volume_up', 'volume_down', 'volume_set', 'mute'):
                    denied('hifi_control', action=action, value=5)
                denied('hifi_control', action='set_pipeline', setting='filter_1x', value='filter')
                denied('hifi_hqplayer_set_pipeline', setting='dither', value='shaper')
                denied('hifi_hqplayer_set_pipeline', setting='shuffle', value='true')
                denied('hifi_hqplayer_load_profile', profile='Studio')
                denied('hifi_hqplayer_output_control', action='apply')
                denied('hqp_status')
                denied('hqp_propose', tool='set_filter1x', choice='filter')
                before = len(seen)
                assert 'error' in request('tools/call', {'name': 'hifi_capabilities', 'arguments': []})
                assert 'error' in request('resources/read', {'uri': 'hifi://zones'})
                assert len(seen) == before

                forwarded('hifi_capabilities')
                forwarded('hifi_now_playing', zone_id='roon:a', extended=True)
                forwarded('hifi_queue', action='read')
                forwarded('hifi_control', action='status')
                forwarded('hifi_search', mode='catalog', query='Solar', profile_id='listener')
                forwarded('hifi_collections', action='streaming_browse', service='qobuz')
                forwarded('hifi_album', action='credits', ref='opaque')
                forwarded('hifi_artist', action='appearances', ref='opaque', profile_id='listener')
                forwarded('hifi_library', action='albums', profile_id='listener')
                forwarded('hifi_favorites', action='status', profile_id='listener', ref='opaque')
                forwarded('hifi_listen_later', action='list', profile_id='listener')
                forwarded('hifi_playlist', action='items', playlist_ref='opaque', limit=5)
                forwarded('hifi_profiles')
                forwarded('hifi_listening_history', limit=10)
                forwarded('hifi_music_details', language='en')
                forwarded('hifi_zone_metadata', action='read')
                native = {'kind': 'album_version', 'ref': 'version', 'album_ref': 'album',
                          'profile_id': 'listener'}
                if mode in ('question', 'preview'):
                    forwarded('hifi_queue', expected={'action': 'read'})
                    denied('hifi_queue', action=None)
                    for action in ['jump', 'reorder', 'remove', 'clear']:
                        denied('hifi_queue', action=action, queue_ref='queue', queue_revision='revision')
                    for action in ['play', 'pause', 'next', 'set_auto_radio']:
                        denied('hifi_control', action=action)
                    for action in ['play', 'queue', 'radio']:
                        denied('hifi_play', action=action, query='Solar')
                    for action in ['play', 'queue', 'next', 'shuffle', 'radio']:
                        denied('hifi_play_ref', action=action, **native)
                    denied('hifi_play', query='Solar')
                    denied('hifi_play_ref', **native)
                    for action in ['add', 'remove']:
                        denied('hifi_favorites', action=action, ref='opaque')
                    denied('hifi_library', action='add', ref='opaque')
                    denied('hifi_listen_later', action='played', ref='opaque')
                    denied('hifi_playlist', action='append_tracks',
                           playlist_ref='opaque', track_refs=['track'])
                    continue
                if mode == 'background':
                    # Without a lease from an app turn, an unattended session may read but never add.
                    denied('hifi_play', action='queue', query='Miles Davis Solar')
                    denied('hifi_play_ref', action='queue', **native)
                    denied('hifi_play', query='Solar')
                    denied('hifi_play_ref', ref='opaque')
                    for action in ['play', 'next', 'shuffle', 'radio', None, ['queue']]:
                        denied('hifi_play_ref', action=action, **native)
                    denied('hifi_queue', action='clear')
                    denied('hifi_control', action='pause')
                    denied('hifi_library', action='add', ref='opaque')
                    denied('hifi_favorites', action='remove', ref='opaque')
                    denied('hifi_listen_later', action='played', ref='opaque')
                    denied('hifi_playlist', action='append_tracks', playlist_ref='opaque', track_refs=['track'])
                    denied('hifi_playlist', action='unknown')
                else:
                    forwarded('hifi_play', action='queue', query='Miles Davis Solar', write=True)
                    forwarded('hifi_play_ref', action='queue', write=True, **native)
                    forwarded('hifi_control', action='pause', write=True)
                    forwarded('hifi_play_ref', action='next', write=True, **native)
                    forwarded('hifi_playlist', action='append_tracks', playlist_ref='opaque', track_refs=['track'])
            finally:
                child.stdin.close()
                child.wait(timeout=3)
    server.shutdown()
for headers, request in seen:
    assert headers['Cookie'] == 'uhc_controller=test' and headers['Origin'] == origin
    assert headers['X-UHC-CSRF-Token'] == 'csrf' and not headers['Authorization']
    assert request['params']['_meta']['io.modelcontextprotocol/protocolVersion'] == '2026-07-28'

# The relay Codex runs for app turns only proves the turn secret and copies bytes.
secret = '0123456789abcdef' * 4
with tempfile.TemporaryDirectory() as directory:
    path = os.path.join(directory, 'mcp.sock')
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(path)
    listener.listen(1)
    with subprocess.Popen([sys.argv[1], '--mcp-proxy', '--local', path],
                          env=dict(os.environ, HIPHIDJ_UHC_MCP_TOKEN=secret),
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        connection, _ = listener.accept()
        with connection, connection.makefile('rwb') as stream:
            assert stream.readline() == secret.encode() + b'\n'
            child.stdin.write(b'{"jsonrpc":"2.0","id":1,"method":"ping"}\n')
            child.stdin.flush()
            assert stream.readline() == b'{"jsonrpc":"2.0","id":1,"method":"ping"}\n'
            stream.write(b'{"jsonrpc":"2.0","id":1,"result":{}}\n')
            stream.flush()
            assert child.stdout.readline() == b'{"jsonrpc":"2.0","id":1,"result":{}}\n'
        # The app ending or revoking the turn ends the relay.
        assert child.wait(timeout=3) == 0
    listener.close()
    for token in ['', 'short', secret.upper()]:
        result = subprocess.run([sys.argv[1], '--mcp-proxy', '--local', path],
                                env=dict(os.environ, HIPHIDJ_UHC_MCP_TOKEN=token),
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=3)
        assert result.returncode == 2, (token, result)
    result = subprocess.run([sys.argv[1], '--mcp-proxy', '--local', path],
                            env=dict(os.environ, HIPHIDJ_UHC_MCP_TOKEN=secret),
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=3)
    assert result.returncode == 1, result  # Nothing listening: the turn is gone.
