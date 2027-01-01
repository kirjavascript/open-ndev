#!/usr/bin/env python3
"""Upload a trusted executable to a local ndevd and wait for disc serving."""
import argparse
import json
from pathlib import Path
import secrets
import time
import urllib.error
import urllib.request

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('file', type=Path)
parser.add_argument('--gc', action='store_true', help='native GameCube DOL')
parser.add_argument('--telemetry', action='store_true', help='instrumented Wii homebrew')
parser.add_argument('--replace', type=int, metavar='RUN_ID', help='reset this running title')
parser.add_argument('--port', type=int, default=8080)
args = parser.parse_args()
name = args.file.name
gc = args.gc or name.lower().endswith('.gc.dol')
if gc and (args.telemetry or args.file.suffix.lower() != '.dol'):
    parser.error('GameCube needs a DOL without Wii telemetry')
if args.file.stat().st_size > 64 << 20:
    parser.error('upload limit is 64 MiB')


def api(path, data=None, content_type='application/json'):
    url = f'http://127.0.0.1:{args.port}/api/v1/{path}'
    headers = {'X-Ndev': '1', 'Content-Type': content_type}
    request = urllib.request.Request(url, data, headers)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as error:
        raise SystemExit(error.read().decode()) from None


boundary = secrets.token_hex(20)
filename = name.replace('"', '_').replace('\\', '_').replace('\r', '_').replace('\n', '_')
form = (f'--{boundary}\r\nContent-Disposition: form-data; name="file"; '
        f'filename="{filename}"\r\n\r\n').encode() + args.file.read_bytes() + f'\r\n--{boundary}--\r\n'.encode()
upload = api('uploads?target=' + ('gc' if gc else 'wii'), form, 'multipart/form-data; boundary=' + boundary)
body = {'upload_id': upload['id'], 'telemetry': args.telemetry}
if args.replace is not None:
    body['replace_run_id'] = args.replace
job_id = api('runs', json.dumps(body).encode())['id']
last = None
while True:
    job = api(f'jobs/{job_id}')
    if job['phase'] != last:
        print(f"Job {job_id}: {job['phase']}", flush=True)
        last = job['phase']
    if job['done']:
        if job['error'] or last != 'serving':
            raise SystemExit(job['error'] or last)
        print(f"Serving run {job['run_id']}")
        break
    if last == 'awaiting_confirmation':
        raise SystemExit('Check the dashboard: ' + job['warning'])
    time.sleep(0.25)
