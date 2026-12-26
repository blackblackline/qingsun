//! Built-in script templates.
//!
//! A template is a runnable starting point, not a stub: every one here uses
//! only `pm` members the sandbox actually implements (see `bridge.rs`), and the
//! tests execute each against the real engine. A template that throws teaches
//! the user the wrong API, so the set stays small and each entry is honest
//! about what it does.
//!
//! The list is data, ordered by phase and grouped for the picker. The picker
//! shows `name` and inserts `body` in full; `description` is the one-line hint
//! shown in the list.

/// Which editor a template is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplatePhase {
    PreRequest,
    PostResponse,
}

impl TemplatePhase {
    /// The value stored on a [`ScriptSnippet`](crate::model::ScriptSnippet).
    pub fn code(self) -> &'static str {
        match self {
            Self::PreRequest => "pre",
            Self::PostResponse => "post",
        }
    }
}

/// One built-in template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptTemplate {
    /// Stable key for tests and telemetry; never shown.
    pub key: &'static str,
    /// Concise label in the picker.
    pub name: &'static str,
    /// One-line explanation, shown under the label.
    pub description: &'static str,
    pub phase: TemplatePhase,
    /// The JavaScript inserted into the editor.
    pub body: &'static str,
}

/// Every built-in template, pre-request first.
pub const TEMPLATES: &[ScriptTemplate] = &[
    ScriptTemplate {
        key: "pre-set-variable",
        name: "设置环境变量",
        description: "把值写入当前环境，后续请求可用 {{name}} 引用",
        phase: TemplatePhase::PreRequest,
        body: "pm.environment.set('变量名', '值');\n",
    },
    ScriptTemplate {
        key: "pre-read-variable",
        name: "读取变量到变量",
        description: "从环境读取值并复制到本次请求的局部变量",
        phase: TemplatePhase::PreRequest,
        body: "var value = pm.environment.get('变量名');\npm.variables.set('副本', value);\n",
    },
    ScriptTemplate {
        key: "pre-timestamp",
        name: "写入时间戳",
        description: "把当前毫秒时间戳存到环境变量 {{timestamp}}",
        phase: TemplatePhase::PreRequest,
        body: "pm.environment.set('timestamp', String(Date.now()));\n",
    },
    ScriptTemplate {
        key: "pre-log",
        name: "打印请求信息",
        description: "把方法和 URL 打到控制台，排查请求是否按预期构造",
        phase: TemplatePhase::PreRequest,
        body: "console.log(pm.request.method, pm.request.url);\n",
    },
    ScriptTemplate {
        key: "post-status-2xx",
        name: "状态码为 2xx",
        description: "断言响应状态在 200–299 之间",
        phase: TemplatePhase::PostResponse,
        body: "pm.test('状态码为 2xx', function () {\n    pm.expect(pm.response.code).to.be.within(200, 299);\n});\n",
    },
    ScriptTemplate {
        key: "post-response-time",
        name: "响应时间低于 2s",
        description: "断言耗时小于 2000 毫秒",
        phase: TemplatePhase::PostResponse,
        body: "pm.test('响应时间低于 2000ms', function () {\n    pm.expect(pm.response.responseTime).to.be.below(2000);\n});\n",
    },
    ScriptTemplate {
        key: "post-json-body",
        name: "响应是 JSON",
        description: "断言 Content-Type 头包含 json",
        phase: TemplatePhase::PostResponse,
        body: "pm.test('返回的是 JSON', function () {\n    pm.expect(pm.response.get('content-type')).to.contain('json');\n});\n",
    },
    ScriptTemplate {
        key: "post-json-field",
        name: "JSON 字段断言",
        description: "解析响应体并断言某个字段的值",
        phase: TemplatePhase::PostResponse,
        body: "pm.test('字段符合预期', function () {\n    var data = pm.response.json();\n    pm.expect(data).to.have.property('字段名', '期望值');\n});\n",
    },
    ScriptTemplate {
        key: "post-extract-variable",
        name: "提取变量",
        description: "从响应 JSON 取字段，存进环境供后续请求引用",
        phase: TemplatePhase::PostResponse,
        body: "var data = pm.response.json();\npm.environment.set('变量名', String(data.字段名));\n",
    },
    ScriptTemplate {
        key: "post-log-body",
        name: "打印响应体",
        description: "把响应正文输出到控制台，便于查看原始内容",
        phase: TemplatePhase::PostResponse,
        body: "console.log(pm.response.text());\n",
    },
];

/// The templates written for `phase`, in declaration order.
pub fn templates_for(phase: TemplatePhase) -> impl Iterator<Item = &'static ScriptTemplate> {
    TEMPLATES
        .iter()
        .filter(move |template| template.phase == phase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_template_has_a_unique_key_and_both_phases_are_covered() {
        let mut keys: Vec<&str> = TEMPLATES.iter().map(|t| t.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), TEMPLATES.len(), "keys must be unique");
        assert!(
            TEMPLATES
                .iter()
                .any(|t| t.phase == TemplatePhase::PreRequest)
        );
        assert!(
            TEMPLATES
                .iter()
                .any(|t| t.phase == TemplatePhase::PostResponse)
        );
    }

    #[test]
    fn every_template_is_non_empty_and_labelled() {
        for template in TEMPLATES {
            assert!(
                !template.name.trim().is_empty(),
                "{} has no name",
                template.key
            );
            assert!(
                !template.body.trim().is_empty(),
                "{} has no body",
                template.key
            );
            assert!(
                !template.description.trim().is_empty(),
                "{} has no hint",
                template.key
            );
        }
    }
}
