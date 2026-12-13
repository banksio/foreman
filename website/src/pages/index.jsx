import React from 'react';
import Link from '@docusaurus/Link';
import Layout from '@theme/Layout';
import styles from './index.module.css';

const description = 'Preview package upgrades, schedule reboots and update Docker Compose projects on Debian-family hosts.';
const guides = [
  ['/maintenance/', 'Preview a run', 'Check package changes and reboot policy before applying updates.'],
  ['/schedules/', 'Schedule maintenance', 'Choose a local time and decide when the host can reboot.'],
  ['/docker/', 'Manage Compose', 'Inspect discovered projects and enroll the ones you trust.'],
  ['/recovery/', 'Troubleshoot a run', 'Find the blocked step and check how to resume safely.'],
];

function Terminal() {
  return (
    <figure className={styles.terminal}>
      <figcaption><span aria-hidden="true">›_</span> Terminal preview</figcaption>
      <pre tabIndex={0} aria-label="Example stack inventory"><code>
        <span className={styles.prompt}>$ </span>foreman docker stacks{'\n\n'}
        <strong>Docker Compose</strong>{'\n'}
        <span className={styles.count}>3 projects · </span>2 enrolled · 1 unenrolled{'\n\n'}
        <strong>STACK ID   MODE        HEALTH   STATUS</strong>{'\n'}
        caddy{'      '}<span className={styles.green}>Managed     Healthy  Eligible</span>{'\n'}
        grafana{'    '}<span className={styles.cyan}>Enrolled</span>{'    Running  '}<span className={styles.grey}>Paused</span>{'\n'}
        paperless{'  '}<span className={styles.grey}>Unenrolled  Running  Discovered</span>{'\n\n'}
        <span className={styles.hint}>Inspect a stack with foreman docker stack show &lt;ID&gt;{'\n'}</span>
        <span className={styles.cyan}>foreman docker stack show caddy</span>
      </code></pre>
    </figure>
  );
}

export default function Home() {
  return (
    <Layout description={description}>
      <main className={styles.home}>
        <section className={styles.hero}>
          <div>
            <p className={styles.eyebrow}>Local Linux maintenance</p>
            <h1>Foreman</h1>
            <p className={styles.description}>{description}</p>
            <div className={styles.actions}>
              <Link className={styles.start} to="/quick-start/">Get started <span aria-hidden="true">→</span></Link>
              <Link className={styles.reference} to="/cli/">CLI reference</Link>
            </div>
          </div>
          <Terminal />
        </section>
        <section className={styles.guides} aria-labelledby="guides">
          <h2 id="guides">Operator guides</h2>
          <div className={styles.links}>
            {guides.map(([to, title, summary]) => (
              <Link to={to} key={to}>
                <strong>{title} <span aria-hidden="true">→</span></strong>
                <span>{summary}</span>
              </Link>
            ))}
          </div>
        </section>
      </main>
    </Layout>
  );
}
