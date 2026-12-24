WITH
-- Optional experiment labels. Supply at most one row per (requirement, attempt).
labels(requirement, attempt, scenario) AS (SELECT NULL, NULL, NULL WHERE 0),
inbound AS (
    SELECT requirement, max(id) AS last_id
    FROM timeline
    WHERE task IS NULL AND event->>'$.kind' = 'handoff' AND event->>'$.direction' = 'inbound'
    GROUP BY requirement
),
reviews AS (
    SELECT DISTINCT t.requirement, t.event->>'$.sourceMessage' AS source
    FROM timeline t LEFT JOIN inbound i USING (requirement)
    WHERE t.task IS NULL AND t.event->>'$.kind' = 'findings_submitted'
      AND t.id > coalesce(i.last_id, 0)
),
summaries AS (
    SELECT t.*, row_number() OVER (
        PARTITION BY t.requirement, t.attempt ORDER BY t.id DESC
    ) AS rn
    FROM timeline t
    WHERE t.task IS NULL AND t.attempt IS NOT NULL
      AND t.event->>'$.kind' = 'coordinator_analysis'
),
samples AS (
    SELECT coalesce(s.event->>'$.provider', 'unknown') AS provider,
           coalesce(s.event->>'$.model', 'unknown') AS model,
           coalesce(s.event->>'$.protocolVersion', 'unknown') AS protocol,
           coalesce(l.scenario, CASE
               WHEN s.id <= i.last_id THEN 'imported'
               WHEN r.source IS NOT NULL THEN 'review'
               WHEN m.target_task_id IS NOT NULL THEN 'target'
               WHEN m.content IN ('确认讨论摘要并生成执行计划','根据已确认的讨论摘要生成执行计划') THEN 'plan-discussion'
               WHEN instr(m.content, '$grill-me') > 0 THEN 'grill'
               WHEN trim(m.content) IN ('$review','只讨论','只讨论，不派工') THEN 'discussion'
               WHEN m.id IS NOT NULL THEN 'normal'
               ELSE 'unknown' END) AS scenario,
           coalesce(s.event->>'$.syncMode', CASE WHEN s.event->>'$.calls' > 1
                    THEN 'mixed' ELSE 'unknown' END) AS sync_mode,
           s.event->>'$.outcome' AS outcome,
           s.event->>'$.calls' AS calls,
           s.event->>'$.input' AS raw_input,
           s.event->>'$.cached' AS cached,
           coalesce(s.event->>'$.inputIncludesCache', 0) AS input_includes_cache,
           s.event->>'$.toolCalls' AS tools,
           s.event->>'$.durationMs' AS ms
    FROM summaries s
    LEFT JOIN labels l USING (requirement, attempt)
    LEFT JOIN inbound i USING (requirement)
    LEFT JOIN messages m ON m.requirement = s.requirement AND m.role = 'user'
        AND m.id = s.event->>'$.sourceMessage'
    LEFT JOIN reviews r ON r.requirement = s.requirement AND r.source = s.event->>'$.sourceMessage'
    WHERE s.rn = 1
    -- AND s.at >= 0 AND s.at < 4102444800000
),
metrics AS (
    SELECT *,
           CASE
               WHEN provider = 'antigravity' AND input_includes_cache != 1
                    AND raw_input IS NOT NULL AND cached IS NOT NULL
               THEN raw_input + cached
               ELSE raw_input
           END AS input,
           CASE
               WHEN provider = 'antigravity' AND input_includes_cache != 1
               THEN CASE WHEN raw_input >= 0 AND cached >= 0 THEN raw_input END
               WHEN cached BETWEEN 0 AND raw_input THEN raw_input - cached
           END AS uncached
    FROM samples
)
SELECT provider, model, protocol, scenario, sync_mode,
       count(*) AS analyses, sum(calls) AS calls,
       count(uncached) AS uncached_n, sum(uncached) AS uncached_tokens, avg(uncached) AS avg_uncached,
       count(input) AS input_n, sum(input) AS input_tokens, avg(input) AS avg_input,
       count(tools) AS tools_n, sum(tools) AS tools, avg(tools) AS avg_tools,
       count(ms) AS timed_n, sum(ms) AS duration_ms, avg(ms) AS avg_ms,
       sum(outcome = 'cancelled') AS cancelled, sum(outcome = 'failed') AS failed,
       1.0 * sum(outcome = 'failed') / nullif(sum(outcome IN ('completed','failed')), 0) AS failure_rate
FROM metrics
GROUP BY provider, model, protocol, scenario, sync_mode
ORDER BY provider, model, protocol, scenario, sync_mode;
