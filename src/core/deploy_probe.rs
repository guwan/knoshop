//! 探测目标机上已存在的手工部署（git 仓库目录 + nginx 站点），
//! 供「一键自动配置」回填表单，实现已有项目的无损接管。

use crate::core::deploy::server_row_for;
use crate::core::ssh;
use crate::error::{AppError, AppResult};
use crate::state::Ctx;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct ExistingDeployment {
    pub code_path: Option<String>,
    pub app_home: Option<String>,
    pub nginx_site: Option<String>,
    pub nginx_config_path: Option<String>,
    pub domain: Option<String>,
    pub listen: Vec<u16>,
    pub app_port: Option<u16>,
    pub root: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProbeExistingRequest {
    pub git_repo: String,
    pub server_id: String,
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

const PROBE_PY: &str = r#"
import glob, json, os, re, sys
repo = (sys.argv[1] or '').strip().rstrip('/')
norm = lambda s: re.sub(r'^https?://(?:[^@/]+@)?', '', s.strip()).removesuffix('.git').rstrip('/').lower()
target = norm(repo)
name = target.rsplit('/', 1)[-1]

dirs = []
for root in ('/app', '/srv', '/opt', '/var/www', '/data', '/www', '/home'):
    if not os.path.isdir(root):
        continue
    for depth in (1, 2, 3):
        for path in sorted(glob.glob(root + '/' + '*/' * depth)):
            cfg = os.path.join(path, '.git', 'config')
            if not os.path.isfile(cfg):
                continue
            try:
                text = open(cfg, encoding='utf-8', errors='replace').read()
            except OSError:
                continue
            urls = [norm(u) for u in re.findall(r'^\s*url\s*=\s*(.+)$', text, re.M)]
            dirs.append((path, target in urls, os.path.basename(path).lower() == name))

code_path = next((p for p, exact, _ in dirs if exact), '') or next((p for p, _, bn in dirs if bn), '')

def match_block(text, open_idx):
    depth = 0
    for i in range(open_idx, len(text)):
        if text[i] == '{':
            depth += 1
        elif text[i] == '}':
            depth -= 1
            if depth == 0:
                return i
    return len(text) - 1

def parse_nginx(path):
    try:
        text = open(path, encoding='utf-8', errors='replace').read()
    except OSError:
        return None
    m = re.search(r'(?m)^\s*server\s*\{', text)
    if not m:
        return None
    o = text.index('{', m.start())
    block = text[m.start():match_block(text, o) + 1]
    def find(pat, src=block):
        mm = re.search(pat, src)
        return mm.group(1).strip() if mm else ''
    ports = sorted({int(p) for p in re.findall(
        r'(?m)^\s*listen\s+(?:\[[^\]]*\]:)?(\d+)', block) if 0 < int(p) < 65536})
    root = find(r'\broot\s+([^;]+);')
    domain = find(r'\bserver_name\s+([^;]+);')
    api_port = None
    proxy_ports = []
    for lm in re.finditer(r'(?m)^\s*location\s+(.+?)\s*\{', block):
        lo = block.index('{', lm.start())
        body = block[lm.end():match_block(block, lo)]
        pp = find(r'\bproxy_pass\s+([^;]+);', body)
        pm = re.search(r':(\d+)(?:/|;|\s|$)', pp)
        if pm:
            proxy_ports.append(int(pm.group(1)))
            if lm.group(1).strip().startswith('/api'):
                api_port = int(pm.group(1))
    score = 0
    base = os.path.basename(path).lower().removesuffix('.conf')
    if code_path and root and (root == code_path or root.startswith(code_path.rstrip('/') + '/')):
        score += 10
    if name and (name in base or name in text.lower()):
        score += 5
    if code_path and os.path.basename(code_path).lower() in text.lower():
        score += 5
    if base.startswith('knoshop-'):
        score += 2
    return {
        'path': path, 'file': os.path.basename(path), 'root': root, 'domain': domain,
        'listen': ports, 'app_port': api_port or (proxy_ports[0] if proxy_ports else None),
        'score': score,
    }

sites = []
for d in ('/etc/nginx/sites-available', '/etc/nginx/conf.d', '/etc/nginx/sites-enabled'):
    for p in sorted(glob.glob(d + '/*')):
        if os.path.isfile(p) and not p.startswith('.') and not p.endswith(('.bak', '.old')):
            info = parse_nginx(p)
            if info and info['score'] > 0:
                sites.append(info)
best = max(sites, key=lambda s: s['score']) if sites else None
out = {
    'codePath': code_path or None,
    'appHome': (best['root'] if best and best['root'] else None) or (
        code_path if code_path and os.path.isfile(os.path.join(code_path, 'index.html')) else None),
    'nginxSite': best['file'] if best else None,
    'nginxConfigPath': best['path'] if best else None,
    'domain': (best['domain'] or None) if best else None,
    'listen': best['listen'] if best else [],
    'appPort': best['app_port'] if best else None,
    'root': (best['root'] or None) if best else None,
}
print(json.dumps(out, ensure_ascii=False))
"#;

pub async fn probe_existing_deployment(
    state: &Arc<Ctx>,
    req: &ProbeExistingRequest,
) -> AppResult<ExistingDeployment> {
    let server = server_row_for(state.store.as_ref(), &req.server_id)?;
    let command = format!(
        "python3 -c {} {}",
        sh_quote(PROBE_PY),
        sh_quote(&req.git_repo)
    );
    let (stdout, stderr, code) = if server.kind == "local" {
        let output = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .output()
            .await
            .map_err(|error| AppError::internal(format!("probe existing failed: {error}")))?;
        (
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
            output.status.code().unwrap_or(-1) as i64,
        )
    } else {
        ssh::exec_command(&server, &state.secret_box, &command).await?
    };
    if code != 0 && !stdout.trim().starts_with('{') {
        return Err(AppError::internal(format!(
            "existing deployment probe failed: {}",
            stderr.trim()
        )));
    }
    let line = stdout
        .lines()
        .find(|line| line.trim().starts_with('{'))
        .unwrap_or("{}");
    serde_json::from_str(line).map_err(|error| {
        AppError::internal(format!("invalid existing deployment probe output: {error}"))
    })
}
