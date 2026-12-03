import { useEffect, useState } from 'react';
import { App, Button, Card, Form, Input, InputNumber, Space, Switch, Typography } from 'antd';
import type { AppSettings } from '@knoshop/contracts';
import { api } from '../../services/api';

export function SettingsPage() {
  const { message } = App.useApp();
  const [settings, setSettings] = useState<AppSettings>();
  const [form] = Form.useForm();

  useEffect(() => {
    api.settings().then((value) => {
      setSettings(value);
      form.setFieldsValue({
        port: value.server.port,
        catalogBaseUrl: value.catalog.baseUrl,
        cacheTtlSeconds: value.catalog.cacheTtlSeconds,
        sessionTtlHours: value.security.sessionTtlHours,
        allowRemoteWithoutTls: value.security.allowRemoteWithoutTls
      });
    }).catch(() => undefined);
  }, [form]);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <Typography.Title level={3} style={{ marginBottom: 0 }}>设置</Typography.Title>
      <Card title="运行配置" style={{ maxWidth: 720 }}>
        <Form
          form={form}
          layout="vertical"
          onFinish={async (values) => {
            try {
              const result = await api.updateSettings(values);
              message.success(result.restartRequired ? '已保存，修改端口需重启服务' : '已保存');
            } catch (caught) {
              message.error(caught instanceof Error ? caught.message : String(caught));
            }
          }}
        >
          <Form.Item name="port" label="监听端口"><InputNumber min={1} max={65535} /></Form.Item>
          <Form.Item name="catalogBaseUrl" label="中台地址"><Input /></Form.Item>
          <Form.Item name="cacheTtlSeconds" label="解析缓存（秒）"><InputNumber min={0} /></Form.Item>
          <Form.Item name="sessionTtlHours" label="会话时长（小时）"><InputNumber min={1} max={720} /></Form.Item>
          <Form.Item name="allowRemoteWithoutTls" label="允许无 TLS 的远程安装" valuePropName="checked">
            <Switch />
          </Form.Item>
          <Button type="primary" htmlType="submit">保存</Button>
        </Form>
      </Card>

      <Card title="修改密码" style={{ maxWidth: 720 }}>
        <Form
          layout="vertical"
          onFinish={async (values) => {
            try {
              await api.changePassword(values.currentPassword, values.newPassword);
              message.success('密码已修改，所有会话已失效，请重新登录');
              window.location.href = '/login';
            } catch (caught) {
              message.error(caught instanceof Error ? caught.message : String(caught));
            }
          }}
        >
          <Form.Item name="currentPassword" label="当前密码" rules={[{ required: true }]}><Input.Password /></Form.Item>
          <Form.Item name="newPassword" label="新密码" rules={[{ required: true, min: 10, message: '至少 10 位' }]}><Input.Password /></Form.Item>
          <Button danger htmlType="submit">修改密码</Button>
        </Form>
      </Card>

      {settings ? (
        <Typography.Text type="secondary">
          中台缓存：{settings.catalog.cacheTtlSeconds}s · 脚本 ref：{settings.scripts.ref} · sha256 校验：{settings.scripts.verifySha256 ? '开启' : '关闭'}
        </Typography.Text>
      ) : null}
    </Space>
  );
}
