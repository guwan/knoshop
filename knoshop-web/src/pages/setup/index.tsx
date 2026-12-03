import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Button, Card, Form, Input, Progress, Typography } from 'antd';
import { api } from '../../services/api';

function strength(password: string): number {
  if (!password) return 0;
  let score = 20;
  if (password.length >= 10) score += 25;
  if (/[A-Z]/.test(password) && /[a-z]/.test(password)) score += 20;
  if (/\d/.test(password)) score += 20;
  if (/[^A-Za-z0-9]/.test(password)) score += 15;
  return Math.min(100, score);
}

export function SetupPage() {
  const navigate = useNavigate();
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.setupStatus().then((status) => { if (status.initialized) navigate('/', { replace: true }); }).catch(() => undefined);
  }, [navigate]);

  return (
    <div style={{ minHeight: '100vh', display: 'grid', placeItems: 'center', background: '#f1f5f9' }}>
      <Card title="首次初始化 knoshop" style={{ width: 440 }}>
        <Typography.Paragraph type="secondary">创建管理员账号。密码至少 10 位，初始化完成后此页面将永久关闭。</Typography.Paragraph>
        <Form
          layout="vertical"
          onFinish={async (values) => {
            setBusy(true);
            setError(undefined);
            try {
              await api.init({ username: values.username, password: values.password, token: values.token });
              navigate('/', { replace: true });
            } catch (caught) {
              setError(caught instanceof Error ? caught.message : String(caught));
            } finally {
              setBusy(false);
            }
          }}
        >
          <Form.Item name="username" label="用户名" rules={[{ required: true, min: 3, max: 64 }]}>
            <Input autoComplete="username" />
          </Form.Item>
          <Form.Item name="password" label="密码" rules={[{ required: true, min: 10, message: '密码至少 10 位' }]}>
            <Input.Password autoComplete="new-password" value={password} onChange={(event) => setPassword(event.target.value)} />
          </Form.Item>
          <Progress percent={strength(password)} showInfo={false} strokeColor={strength(password) < 60 ? '#ef4444' : '#22c55e'} />
          <Form.Item name="confirm" label="确认密码" dependencies={['password']} rules={[
            { required: true, message: '请再次输入密码' },
            ({ getFieldValue }) => ({ validator: (_rule, value) => value === getFieldValue('password') ? Promise.resolve() : Promise.reject(new Error('两次密码不一致')) })
          ]}>
            <Input.Password autoComplete="new-password" />
          </Form.Item>
          <Form.Item name="token" label="初始化令牌（如安装脚本已生成）">
            <Input placeholder="可选" />
          </Form.Item>
          {error ? <Typography.Text type="danger">{error}</Typography.Text> : null}
          <Button type="primary" htmlType="submit" block loading={busy} style={{ marginTop: 8 }}>创建管理员并进入控制台</Button>
        </Form>
      </Card>
    </div>
  );
}
