import { useState } from 'react';
import { App, Button, Card, Form, Input, Space, Typography } from 'antd';
import { adminApi } from '../../services/api';

export function ResolveTestPage() {
  const { message } = App.useApp();
  const [result, setResult] = useState<unknown>();
  const [busy, setBusy] = useState(false);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div><Typography.Title level={3} style={{ marginBottom: 0 }}>解析测试台</Typography.Title><Typography.Text type="secondary">与生产使用同一套解析服务代码，前端不做模拟</Typography.Text></div>
      <Card style={{ maxWidth: 900 }}>
        <Form layout="vertical" initialValues={{ osFamily: 'ubuntu', osVersion: '26.04', arch: 'x86_64', packCode: 'standard' }}
          onFinish={async (values) => {
            setBusy(true);
            try { setResult(await adminApi.resolveTest(values)); }
            catch (error) { message.error(String(error)); setResult(undefined); }
            finally { setBusy(false); }
          }}>
          <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 16 }}>
            <Form.Item name="osFamily" label="OS Family"><Input /></Form.Item>
            <Form.Item name="osVersion" label="OS Version"><Input /></Form.Item>
            <Form.Item name="arch" label="架构"><Input /></Form.Item>
            <Form.Item name="packCode" label="服务包"><Input /></Form.Item>
          </div>
          <Button type="primary" htmlType="submit" loading={busy}>解析</Button>
        </Form>
      </Card>
      {result ? (
        <Card title="解析结果">
          <pre style={{ background: '#0f172a', color: '#cbd5e1', padding: 16, borderRadius: 8, overflow: 'auto', maxHeight: 600 }}>
            {JSON.stringify(result, null, 2)}
          </pre>
        </Card>
      ) : null}
    </Space>
  );
}
