"""Track persistent maintenance failures in a single bot-owned issue."""

import json
import os
import subprocess

MARKER = '<!-- lqpm:maintenance:v1 -->'
TITLE = 'Registry maintenance needs attention'


def api(endpoint, *, paginate=False, **fields):
    args = ['gh', 'api']
    if paginate:
        args += ['--paginate', '--slurp']
    if 'state' in fields:
        args += ['--method', 'PATCH']
    for key, value in fields.items():
        args += ['-f', f'{key}={value}']
    args.append(f"repos/{os.environ['GITHUB_REPOSITORY']}/{endpoint}")
    return json.loads(subprocess.check_output(args, text=True))


def owned(issue):
    return ('pull_request' not in issue and issue['user']['login'] == 'github-actions[bot]'
            and (issue.get('body') or '').startswith(MARKER))


def persistent(runs, current):
    prior = [r['conclusion'] for r in runs if r['id'] < current
             and r['conclusion'] not in (None, 'cancelled', 'skipped')]
    return len(prior) >= 2 and all(c in ('failure', 'timed_out') for c in prior[:2])


def reconcile(failed, run_id, url):
    pages = api('issues?state=open&creator=github-actions%5Bbot%5D&per_page=100', paginate=True)
    issue = next((i for page in pages for i in page if owned(i)), None)
    if not failed:
        if issue:
            api(f"issues/{issue['number']}", state='closed', state_reason='completed')
        return
    if issue:
        return
    history = api('actions/workflows/sync.yml/runs?branch=main&per_page=15')
    if persistent(history['workflow_runs'], run_id):
        body = (f'{MARKER}\nThe last three maintenance runs failed. '
                f'[Check the latest run]({url}).\n\n'
                'This issue closes automatically after a successful run.')
        api('issues', title=TITLE, body=body)


if __name__ == '__main__':
    run_id = int(os.environ['GITHUB_RUN_ID'])
    url = f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{run_id}"
    reconcile('failure' in os.environ['RESULTS'].split(), run_id, url)
