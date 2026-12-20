#!/usr/bin/python3
import json
import os
import sys
import urllib.parse

arguments = sys.argv[1:]
with open(os.environ['BILISTREAM_TEST_YOUTUBE_CALLS'], 'a') as stream:
    stream.write(json.dumps(arguments) + '\n')
url = urllib.parse.urlparse(next(argument for argument in arguments if argument.startswith('https://www.youtube.com/')))
video_id = urllib.parse.parse_qs(url.query).get('v', ['SM4HBbF7kBY'])[0]
mode = os.environ.get('BILISTREAM_TEST_YOUTUBE_MODE', 'correct')
if mode == 'error' or (mode == 'selected_error' and url.path == '/watch'):
    sys.stderr.write('ERROR: [youtube] HTTP Error 503\n')
    sys.exit(1)
if mode == 'wrong_video':
    video_id = 'SM4HBbF7kBY'
if mode == 'channel_fallback':
    if url.path == '/watch' and video_id != 'NewVid00001':
        live_status = 'was_live'
    elif url.path != '/watch':
        video_id = 'NewVid00001'
        live_status = 'is_live'
    else:
        live_status = 'is_live'
else:
    live_status = 'was_live' if mode == 'archive' or (mode == 'selected_archive' and url.path == '/watch') else 'is_live'
print(json.dumps({
    'id': video_id,
    'title': 'source ' + video_id,
    'channel_id': 'UCother' if mode == 'wrong_channel' else 'UCexample',
    'live_status': live_status,
}))
print('https://example.invalid/' + video_id + '.m3u8')
