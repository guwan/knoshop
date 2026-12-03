import { useEffect, useState } from 'react';
import { App, Button, Form, Input, InputNumber, Modal, Select, Space, Table, Tag, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import type { CreateServerRequest, ServerInfo, TestServerResult } from '@knoshop/contracts';
import { api } from '../../services/api';
import { AppError } from '../../components/AppError';

export function ServersPage() {
  const { message, modal } = App.useApp();
  const [servers, setServers] = useState<ServerInfo[]>([]);
  const [error, setError] = useState<unknown>();
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<ServerInfo>();
  const [form] = Form.useForm<CreateServerRequest>();

  const load = () => {
    setError(undefined);
    api.servers().then(setServers).catch(setError);
  };
  useEffect(load, []);

  const edit = (server?: ServerInfo) => {
    setEditing(server);
    form.resetFields();
    if (server) form.setFieldsValue({
      name: server.name, kind: server.kind, host: server.host, port: server.port,
      username: server.username, authType: server.authType, sudoMode: server.sudoMode,
      hostKeyFp: server.hostKeyFp
    });
    else form.setFieldsValue({ kind: 'ssh', port: 22, authType: 'privateKey', sudoMode: 'nopasswd' });
    setOpen(true);
  };

  const columns: ColumnsType<ServerInfo> = [
    { title: '名称', dataIndex: 'name' },
    { title: '类型', dataIndex: 'kind', render: (value: string) => <Tag color={value === 'local' ? 'blue' : 'default'}>{value}</Tag> },
    { title: '地址', render: (_: unknown, row) => row.kind === 'local' ? '本机' : `${row.username}@${row.host}:${row.port}` },
    { title: '状态', dataIndex: 'status', render: (value: string) => <Tag color={value === 'online' ? 'green' : 'default'}>{value}</Tag> },
    { title: '指纹', dataIndex: 'hostKeyFp', render: (value?: string) => <Typography.Text code>{value ? value.slice(0, 20) + '…' : '-'}</Typography.Text> },
    {
      title: '操作', key: 'actions',
      render: (_: unknown, row) => (
        <Space>
          <Button type="link" onClick={() => edit(row)}>编辑</Button>
          <Button type="link" onClick={async () => {
            const result: TestServerResult = await api.testServer(row.id);
            modal.info({
              title: result.ok ? '连接成功' : '连接失败',
              content: (
                <div>
                  <div>耗时：{result.latencyMs} ms</div>
                  <div>指纹：{result.fingerprint ? `${result.fingerprint.family} ${result.fingerprint.version} / ${result.fingerprint.arch}` : '-'}</div>
                  <div>Host Key：{result.hostKeyFp ?? '-'}</div>
                  <div>sudo：{result.sudoAvailable ? '可用' : '不可用'}</div>
                  {result.error ? <div style={{ color: 'red' }}>{result.error}</div> : null}
                </div>
              )
            });
            load();
          }}>测试连接</Button>
          {row.kind !== 'local' ? (
            <Button type="link" danger onClick={() => modal.confirm({
              title: `删除 ${row.name}？`,
              onOk: async () => { await api.deleteServer(row.id); load(); }
            })}>删除</Button>
          ) : null}
        </Space>
      )
    }
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <Typography.Title level={3} style={{ marginBottom: 0 }}>服务器管理</Typography.Title>
        <Space>
          <Button onClick={load}>刷新</Button>
          <Button type="primary" onClick={() => edit()}>新增服务器</Button>
        </Space>
      </div>
      {error ? <AppError error={error} onRetry={load} /> : null}
      <Table rowKey="id" dataSource={servers} columns={columns} pagination={false} scroll={{ x: 900 }} />

      <Modal
        title={editing ? '编辑服务器' : '新增服务器'}
        open={open}
        onCancel={() => setOpen(false)}
        onOk={async () => {
          const values = await form.validateFields();
          try {
            if (editing) await api.updateServer(editing.id, values);
            else await api.createServer(values);
            message.success('已保存');
            setOpen(false);
            load();
          } catch (caught) {
            message.error(caught instanceof Error ? caught.message : String(caught));
          }
        }}
      >
        <Form form={form} layout="vertical">
          <Form.Item name="name" label="名称" rules={[{ required: true }]}><Input /></Form.Item>
          <Form.Item name="kind" label="类型" rules={[{ required: true }]}>
            <Select options={[{ value: 'ssh', label: 'SSH 远程机' }, { value: 'local', label: '本机' }]} />
          </Form.Item>
          <Form.Item name="host" label="主机"><Input placeholder="10.0.0.5" /></Form.Item>
          <Form.Item name="port" label="SSH 端口"><InputNumber min={1} max={65535} /></Form.Item>
          <Form.Item name="username" label="用户名"><Input placeholder="root" /></Form.Item>
          <Form.Item name="authType" label="认证方式">
            <Select options={[{ value: 'privateKey', label: '私钥' }, { value: 'password', label: '密码' }, { value: 'none', label: '无' }]} />
          </Form.Item>
          <Form.Item name="secret" label="私钥或密码（保存后不可逆读）"><Input.Password /></Form.Item>
          <Form.Item name="sudoMode" label="sudo 模式">
            <Select options={[{ value: 'nopasswd', label: 'NOPASSWD' }, { value: 'password', label: '密码（stdin）' }, { value: 'none', label: '不使用 sudo' }]} />
          </Form.Item>
          <Form.Item name="hostKeyFp" label="Host Key 指纹"><Input placeholder="SHA256:..." /></Form.Item>
        </Form>
      </Modal>
    </Space>
  );
}
