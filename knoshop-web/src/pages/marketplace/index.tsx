import { useEffect, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { App, Button, Card, Col, Empty, List, Modal, Row, Space, Spin, Tag, Typography } from 'antd';
import type { PackDetail, PackSummary } from '@knoshop/contracts';
import { api, currentServerId } from '../../services/api';
import { AppError } from '../../components/AppError';
import { ServerSwitcher } from '../../components/ServerSwitcher';

export function MarketplacePage() {
  const navigate = useNavigate();
  const { message } = App.useApp();
  const [packs, setPacks] = useState<PackSummary[]>([]);
  const [error, setError] = useState<unknown>();
  const [loading, setLoading] = useState(true);
  const [detail, setDetail] = useState<PackDetail>();
  const [server, setServer] = useState(currentServerId());

  const load = () => {
    setLoading(true);
    setError(undefined);
    api.packs(server).then(setPacks).catch(setError).finally(() => setLoading(false));
  };
  useEffect(load, [server]);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <div>
          <Typography.Title level={3} style={{ marginBottom: 0 }}>服务包市场</Typography.Title>
          <Typography.Text type="secondary">版本来自中台解析结果，安装前请核对</Typography.Text>
        </div>
        <Space>
          <ServerSwitcher compact />
          <Button onClick={load}>刷新</Button>
        </Space>
      </div>

      {error ? <AppError error={error} onRetry={load} /> : null}
      {loading ? <Spin tip="正在解析版本…" /> : null}

      {!loading && packs.length === 0 && !error ? <Empty description="没有可用的服务包" /> : null}

      <Row gutter={[16, 16]}>
        {packs.map((pack) => (
          <Col xs={24} md={12} lg={8} key={pack.code}>
            <Card
              title={<Space><span>{pack.name}</span><Tag color="blue">{pack.code}</Tag></Space>}
              extra={
                <Button
                  type="primary"
                  disabled={pack.unresolved}
                  onClick={async () => {
                    try {
                      setDetail(await api.pack(pack.code, server));
                    } catch (caught) {
                      message.error(caught instanceof Error ? caught.message : String(caught));
                    }
                  }}
                >
                  {pack.unresolved ? '版本不可用' : '安装'}
                </Button>
              }
            >
              <Typography.Paragraph type="secondary">{pack.description ?? '暂无描述'}</Typography.Paragraph>
              <List
                size="small"
                dataSource={pack.items}
                renderItem={(item) => (
                  <List.Item>
                    <Space style={{ width: '100%', justifyContent: 'space-between' }}>
                      <Typography.Text strong>{item.key}</Typography.Text>
                      <Space>
                        <Typography.Text code>{item.version}</Typography.Text>
                        <Tag>{item.method}</Tag>
                        <Typography.Text type="secondary">{item.source}</Typography.Text>
                      </Space>
                    </Space>
                  </List.Item>
                )}
              />
            </Card>
          </Col>
        ))}
      </Row>

      <Modal
        title={detail ? `即将安装：${detail.name}` : ''}
        open={Boolean(detail)}
        onCancel={() => setDetail(undefined)}
        okText="确认安装"
        onOk={async () => {
          if (!detail) return;
          try {
            const job = await api.createJob({ serverId: server, packCode: detail.code });
            setDetail(undefined);
            message.success(`作业 ${job.id.slice(0, 8)} 已创建`);
            navigate('/jobs');
          } catch (caught) {
            message.error(caught instanceof Error ? caught.message : String(caught));
          }
        }}
      >
        {detail ? (
          <>
            <Typography.Paragraph>
              目标系统：{detail.os.family} {detail.os.version} / {detail.os.arch} · 匹配：{detail.os.matched}
            </Typography.Paragraph>
            <List
              size="small"
              bordered
              dataSource={detail.items}
              renderItem={(item) => (
                <List.Item>
                  <Space style={{ width: '100%', justifyContent: 'space-between' }}>
                    <span>{item.key}</span>
                    <Space>
                      <Typography.Text code>{item.version}</Typography.Text>
                      {item.alternatives.length > 0 ? <Typography.Text type="secondary">可选：{item.alternatives.join(', ')}</Typography.Text> : null}
                    </Space>
                  </Space>
                </List.Item>
              )}
            />
            <Typography.Paragraph type="secondary" style={{ marginTop: 12 }}>
              脚本：{detail.script.repo} @ {detail.script.ref} · sha256 {detail.script.sha256.slice(0, 12)}…
            </Typography.Paragraph>
          </>
        ) : null}
      </Modal>
    </Space>
  );
}
