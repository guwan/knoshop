import { useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Alert, Button, Card, Form, Input, Typography } from 'antd';
import { adminApi } from '../../services/api';

export function LoginPage() {
  const navigate = useNavigate();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  return (
    <div style={{ minHeight: '100vh', display: 'grid', placeItems: 'center', background: '#f0fdfa' }}>
      <Card title="knoshop 中台管理端" style={{ width: 400 }}>
        <Typography.Paragraph type="secondary">仅限内部人员使用，请勿对公网匿名开放。</Typography.Paragraph>
        <Form layout="vertical" onFinish={async (values) => {
          setBusy(true); setError(undefined);
          try { await adminApi.login(values.username, values.password); navigate('/os-releases', { replace: true }); }
          catch (caught) { setError(caught instanceof Error ? caught.message : String(caught)); }
          finally { setBusy(false); }
        }}>
          {error ? <Alert type="error" showIcon message={error} style={{ marginBottom: 12 }} /> : null}
          <Form.Item name="username" label="账号" rules={[{ required: true }]}><Input autoComplete="username" /></Form.Item>
          <Form.Item name="password" label="密码" rules={[{ required: true }]}><Input.Password autoComplete="current-password" /></Form.Item>
          <Button type="primary" htmlType="submit" block loading={busy}>登录</Button>
        </Form>
      </Card>
    </div>
  );
}
