import { useEffect, useState } from 'react';
import { App, Button, Form, Input, Modal, Select, Space, Switch, Table, Typography } from 'antd';
import { adminApi, type ScriptRow } from '../../services/api';

type Pack = { id: string; code: string; name: string };

export function ScriptsPage() {
  const { message } = App.useApp();
  const [packs, setPacks] = useState<Pack[]>([]);
  const [packCode, setPackCode] = useState('standard');
  const [rows, setRows] = useState<ScriptRow[]>([]);
  const [open, setOpen] = useState(false);
  const [form] = Form.useForm<ScriptRow & { published: boolean }>();

  useEffect(() => {
    adminApi.packs().then((list) => { setPacks(list as Pack[]); if (list.length > 0) setPackCode(list[0]!.code); }).catch(() => undefined);
  }, []);
  useEffect(() => { adminApi.scripts(packCode).then(setRows).catch(() => setRows([])); }, [packCode]);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
        <div><Typography.Title level={3} style={{ marginBottom: 0 }}>脚本管理</Typography.Title><Typography.Text type="secondary">ref 只允许 tag 或 commit sha；校验和不匹配将终止作业</Typography.Text></div>
        <Space>
          <Select value={packCode} onChange={setPackCode} style={{ width: 180 }} options={packs.map((p) => ({ value: p.code, label: p.name }))} />
          <Button type="primary" onClick={() => { form.resetFields(); form.setFieldsValue({ published: true }); setOpen(true); }}>新增脚本</Button>
        </Space>
      </div>
      <Table rowKey="sha256" dataSource={rows} pagination={false} columns={[
        { title: '仓库', dataIndex: 'repo' },
        { title: 'ref', dataIndex: 'ref' },
        { title: '路径', dataIndex: 'path' },
        { title: 'sha256', dataIndex: 'sha256', render: (v: string) => <Typography.Text code>{v.slice(0, 16)}…</Typography.Text> },
        { title: '已发布', dataIndex: 'publishedAt', render: (v?: string) => v ? '是' : '否' }
      ]} />
      <Modal title="新增脚本" open={open} onCancel={() => setOpen(false)} onOk={async () => {
        const values = await form.validateFields();
        try { await adminApi.createScript({ ...values, packCode }); message.success('已保存'); setOpen(false); adminApi.scripts(packCode).then(setRows); }
        catch (error) { message.error(String(error)); }
      }}>
        <Form form={form} layout="vertical">
          <Form.Item name="repo" label="仓库" rules={[{ required: true }]}><Input placeholder="github.com/org/knoshop" /></Form.Item>
          <Form.Item name="ref" label="ref（tag 或 commit sha）" rules={[{ required: true }]}><Input placeholder="v0.4.2" /></Form.Item>
          <Form.Item name="path" label="脚本路径" rules={[{ required: true }]}><Input placeholder="scripts/packs/standard/install.sh" /></Form.Item>
          <Form.Item name="sha256" label="sha256" rules={[{ required: true, len: 64 }]}><Input /></Form.Item>
          <Form.Item name="published" label="立即发布" valuePropName="checked"><Switch /></Form.Item>
        </Form>
      </Modal>
    </Space>
  );
}
