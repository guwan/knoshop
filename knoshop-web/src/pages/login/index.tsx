import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Alert, Button, Card, Checkbox, Form, Input, Typography } from 'antd';
import { api, RequestError } from '../../services/api';

const LOCK_KEY = 'knoshop:login-failures';

export function LoginPage() {
  const navigate = useNavigate();
  const [failures, setFailures] = useState(Number(localStorage.getItem(LOCK_KEY) ?? 0));
  const [lockedUntil, setLockedUntil] = useState(Number(localStorage.getItem('knoshop:lock-until') ?? 0));
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.me().then(() => navigate('/', { replace: true })).catch(() => undefined);
    api.setupStatus().then((status) => { if (!status.initialized) navigate('/setup', { replace: true }); }).catch(() => undefined);
  }, [navigate]);

  const remaining = Math.max(0, 5 - failures);

  return (
    <div style={{ minHeight: '100vh', display: 'grid', placeItems: 'center', background: '#f1f5f9' }}>
      <Card title="登录 knoshop" style={{ width: 400 }}>
        {lockedUntil > Date.now() ? (
          <Alert type="error" showIcon message={`账号已锁定，请 ${Math.ceil((lockedUntil - Date.now()) / 60000)} 分钟后再试`} />
        ) : (
          <Form
            layout="vertical"
            onFinish={async (values) => {
              setBusy(true);
              setError(undefined);
              try {
                await api.login({ username: values.username, password: values.password });
                localStorage.removeItem(LOCK_KEY);
                localStorage.removeItem('knoshop:lock-until');
                navigate('/', { replace: true });
              } catch (caught) {
                const next = failures + 1;
                setFailures(next);
                localStorage.setItem(LOCK_KEY, String(next));
                if (next >= 5) {
                  const until = Date.now() + 5 * 60_000;
                  setLockedUntil(until);
                  localStorage.setItem('knoshop:lock-until', String(until));
                }
                setError(caught instanceof RequestError ? caught.message : String(caught));
              } finally {
                setBusy(false);
              }
            }}
          >
            {error ? <Alert type="error" showIcon message={error} description={`剩余尝试次数：${remaining}`} style={{ marginBottom: 16 }} /> : null}
            <Form.Item name="username" label="账号" rules={[{ required: true }]}><Input autoComplete="username" /></Form.Item>
            <Form.Item name="password" label="密码" rules={[{ required: true }]}><Input.Password autoComplete="current-password" /></Form.Item>
            <Form.Item name="remember" valuePropName="checked"><Checkbox>记住我</Checkbox></Form.Item>
            <Button type="primary" htmlType="submit" block loading={busy} disabled={lockedUntil > Date.now()}>登录</Button>
            <Typography.Paragraph type="secondary" style={{ marginTop: 16, marginBottom: 0 }}>
              连续失败 5 次将锁定 5 分钟。
            </Typography.Paragraph>
          </Form>
        )}
      </Card>
    </div>
  );
}
