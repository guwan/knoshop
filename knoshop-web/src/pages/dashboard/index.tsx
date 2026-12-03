import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { Button, Card, Col, Row, Space, Statistic, Tag, Typography } from 'antd';
import type { JobInfo, ServerInfo, SystemInfo } from '@knoshop/contracts';
import { api, currentServerId, setCurrentServerId } from '../../services/api';
import { ServerSwitcher } from '../../components/ServerSwitcher';

const stateColor: Record<string, string> = {
  succeeded: 'green', running: 'blue', failed: 'red', queued: 'default', cancelled: 'orange'
};

export function DashboardPage() {
  const navigate = useNavigate();
  const [system, setSystem] = useState<SystemInfo>();
  const [servers, setServers] = useState<ServerInfo[]>([]);
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [current, setCurrent] = useState(currentServerId());

  useEffect(() => {
    api.systemInfo().then(setSystem).catch(() => undefined);
    api.servers().then(setServers).catch(() => undefined);
    api.jobs().then((list) => setJobs(list.slice(0, 5))).catch(() => undefined);
  }, []);

  return (
    <Space direction="vertical" size={20} style={{ width: '100%' }}>
      <div>
        <Typography.Title level={3} style={{ marginBottom: 4 }}>服务器概览</Typography.Title>
        <Typography.Text type="secondary">当前目标机：<ServerSwitcher compact /></Typography.Text>
      </div>

      <Row gutter={[16, 16]}>
        <Col xs={24} md={12} lg={8}>
          <Card title="本机信息" extra={<Tag color="blue">knoshop</Tag>}>
            <Space direction="vertical">
              <Statistic title="主机名" value={system?.hostname ?? '-'} valueStyle={{ fontSize: 20 }} />
              <Typography.Text>OS：{system ? `${system.family} ${system.version}` : '-'}</Typography.Text>
              <Typography.Text>架构：{system?.arch ?? '-'}</Typography.Text>
              <Typography.Text>版本：{system?.knoshopVersion ?? '-'} · 端口：{system?.port ?? '-'}</Typography.Text>
            </Space>
          </Card>
        </Col>
        {servers.map((server) => (
          <Col xs={24} md={12} lg={8} key={server.id}>
            <Card
              hoverable
              title={server.name}
              extra={<Tag color={server.status === 'online' ? 'green' : 'default'}>{server.status}</Tag>}
              onClick={() => { setCurrent(server.id); setCurrentServerId(server.id); }}
              style={{ borderColor: current === server.id ? '#2563eb' : undefined, borderWidth: current === server.id ? 2 : 1 }}
            >
              <Space direction="vertical">
                <Typography.Text>{server.kind === 'local' ? '本机' : `${server.username}@${server.host}:${server.port}`}</Typography.Text>
                <Typography.Text type="secondary">{server.fingerprint ? `${server.fingerprint.family} ${server.fingerprint.version} / ${server.fingerprint.arch}` : '尚未测试连接'}</Typography.Text>
              </Space>
            </Card>
          </Col>
        ))}
        <Col xs={24} md={12} lg={8}>
          <Card title="快捷操作">
            <Space direction="vertical" style={{ width: '100%' }}>
              <Button type="primary" block onClick={() => navigate('/marketplace')}>安装服务包</Button>
              <Button block onClick={() => navigate('/servers')}>添加服务器</Button>
              <Button block onClick={() => navigate('/jobs')}>查看作业中心</Button>
            </Space>
          </Card>
        </Col>
      </Row>

      <Card title="最近作业" extra={<Button type="link" onClick={() => navigate('/jobs')}>全部</Button>}>
        {jobs.length === 0 ? <Typography.Text type="secondary">暂无作业</Typography.Text> : (
          <Space direction="vertical" style={{ width: '100%' }}>
            {jobs.map((job) => (
              <div key={job.id} style={{ display: 'flex', justifyContent: 'space-between' }}>
                <Typography.Text code>{job.id.slice(0, 8)}</Typography.Text>
                <Typography.Text>{job.packCode}</Typography.Text>
                <Tag color={stateColor[job.status]}>{job.status}</Tag>
                <Typography.Text type="secondary">{new Date(job.createdAt).toLocaleString()}</Typography.Text>
              </div>
            ))}
          </Space>
        )}
      </Card>
    </Space>
  );
}
