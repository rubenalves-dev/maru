use std::{fmt, sync::Arc};

use axum::{
    http::{HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};

/// Data handed to a custom docs UI renderer.
pub struct DocsPage<'a> {
    pub title: &'a str,
    pub openapi_path: &'a str,
}

/// Which UI renders the docs page.
#[derive(Clone)]
pub enum DocsUi {
    /// Small self-contained page embedded in the framework. Makes no network
    /// requests, so it works offline and in air-gapped deployments.
    Builtin,
    /// Scalar API Reference. The script may come from a CDN or be served
    /// locally via [`DocsConfig::asset`].
    Scalar { script_url: String },
    /// Renders the entire page yourself.
    Custom(Arc<dyn for<'a> Fn(&DocsPage<'a>) -> String + Send + Sync>),
}

impl fmt::Debug for DocsUi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin => f.write_str("Builtin"),
            Self::Scalar { script_url } => f
                .debug_struct("Scalar")
                .field("script_url", script_url)
                .finish(),
            Self::Custom(_) => f.write_str("Custom(..)"),
        }
    }
}

impl DocsUi {
    /// Scalar loaded from the public jsDelivr CDN (requires internet access).
    pub fn scalar_cdn() -> Self {
        Self::Scalar {
            script_url: "https://cdn.jsdelivr.net/npm/@scalar/api-reference".into(),
        }
    }

    /// Scalar loaded from a custom URL, e.g. a locally served bundle.
    pub fn scalar(script_url: impl Into<String>) -> Self {
        Self::Scalar {
            script_url: script_url.into(),
        }
    }
}

pub(crate) fn render_docs_page(ui: &DocsUi, title: &str, openapi_path: &str) -> String {
    let page = DocsPage {
        title,
        openapi_path,
    };
    match ui {
        DocsUi::Builtin => builtin_docs_html(&page),
        DocsUi::Scalar { script_url } => scalar_docs_html(&page, script_url),
        DocsUi::Custom(render) => render(&page),
    }
}

pub(crate) fn docs_asset_path_allowed(asset_path: &str, docs_path: &str) -> bool {
    let prefix = if docs_path == "/" {
        "/".to_owned()
    } else {
        format!("{}/", docs_path.trim_end_matches('/'))
    };
    asset_path.starts_with(&prefix) && asset_path.len() > prefix.len()
}

pub(crate) fn docs_asset_response(bytes: &'static [u8], content_type: &'static str) -> Response {
    (
        StatusCode::OK,
        [(CONTENT_TYPE, HeaderValue::from_static(content_type))],
        bytes,
    )
        .into_response()
}

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn fill_template(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_owned();
    for (key, value) in vars {
        out = out.replace(key, value);
    }
    out
}

fn scalar_docs_html(page: &DocsPage<'_>, script_url: &str) -> String {
    fill_template(
        SCALAR_DOCS_TEMPLATE,
        &[
            ("__TITLE__", &escape_html(page.title)),
            ("__OPENAPI_PATH__", &escape_html(page.openapi_path)),
            ("__SCRIPT_URL__", &escape_html(script_url)),
        ],
    )
}

fn builtin_docs_html(page: &DocsPage<'_>) -> String {
    fill_template(
        BUILTIN_DOCS_TEMPLATE,
        &[
            ("__TITLE__", &escape_html(page.title)),
            ("__OPENAPI_PATH__", &escape_html(page.openapi_path)),
        ],
    )
}

const SCALAR_DOCS_TEMPLATE: &str = r##"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <title>__TITLE__</title>
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <style>body{margin:0}</style>
  </head>
  <body>
    <script id="api-reference" data-url="__OPENAPI_PATH__"></script>
    <script src="__SCRIPT_URL__"></script>
    <script>
      // Scalar stores client auth state in local storage. This forwards the
      // token from the public /auth/token response into Scalar's auth store.
      const originalFetch = window.fetch.bind(window);
      window.fetch = async (...args) => {
        const response = await originalFetch(...args);
        try {
          const req = args[0];
          const url = typeof req === 'string' ? req : req.url;
          if (url.includes('/auth/token') && response.ok) {
            const body = await response.clone().json();
            if (body && typeof body.token === 'string') {
              localStorage.setItem('scalar_auth_bearerAuth', JSON.stringify({ token: body.token }));
              localStorage.setItem('selectedSecuritySchemes', JSON.stringify(['bearerAuth']));
            }
          }
        } catch (_) {}
        return response;
      };
    </script>
  </body>
</html>"##;

const BUILTIN_DOCS_TEMPLATE: &str = r##"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <title>__TITLE__</title>
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <style>
      body{margin:0;font:14px/1.5 system-ui,sans-serif;color:#1f2328;background:#fff}
      header{padding:16px 24px;border-bottom:1px solid #d0d7de;display:flex;align-items:baseline;gap:12px}
      header h1{margin:0;font-size:20px}
      .version{color:#656d76}
      main{padding:16px 24px;max-width:1100px}
      .desc{color:#57606a;white-space:pre-wrap}
      .group h2{font-size:15px;margin:24px 0 8px;text-transform:uppercase;letter-spacing:.04em;color:#57606a}
      .op{border:1px solid #d0d7de;border-radius:6px;padding:10px 12px;margin:8px 0}
      .op-head{display:flex;align-items:baseline;gap:8px;flex-wrap:wrap}
      .method{font-weight:600;font-size:12px;padding:1px 6px;border-radius:4px;color:#fff}
      .m-get{background:#1a7f37}.m-post{background:#0969da}.m-put{background:#9a6700}
      .m-patch{background:#8250df}.m-delete{background:#cf222e}.m-head,.m-options,.m-trace{background:#656d76}
      .path{font-family:ui-monospace,monospace;font-size:13px}
      .summary{color:#57606a}
      .deprecated{color:#cf222e;font-size:12px;font-weight:600}
      details{margin-top:6px}
      summary{cursor:pointer;color:#0969da}
      pre{background:#f6f8fa;padding:8px;border-radius:4px;overflow:auto;font-size:12px}
      .resp{display:flex;gap:8px;margin:4px 0}
      .status{font-family:ui-monospace,monospace;font-weight:600}
      #error{color:#cf222e;white-space:pre-wrap}
    </style>
  </head>
  <body data-openapi-path="__OPENAPI_PATH__">
    <header>
      <h1 id="heading">__TITLE__</h1>
      <span id="version" class="version"></span>
    </header>
    <main>
      <div id="meta"></div>
      <div id="app">Loading API reference&hellip;</div>
    </main>
    <script>
      const root = document.getElementById('app');
      const methods = ['get','put','post','delete','options','head','patch','trace'];
      function el(tag, className, text) {
        const node = document.createElement(tag);
        if (className) node.className = className;
        if (text !== undefined && text !== null) node.textContent = String(text);
        return node;
      }
      function schemaSummary(schema) {
        if (!schema || typeof schema !== 'object') return '';
        if (schema.$ref) return schema.$ref.split('/').pop();
        if (schema.type === 'array') return '[' + schemaSummary(schema.items) + ']';
        if (schema.enum) return 'enum(' + schema.enum.join(' | ') + ')';
        if (schema.oneOf) return 'oneOf(' + schema.oneOf.map(schemaSummary).join(' | ') + ')';
        if (schema.anyOf) return 'anyOf(' + schema.anyOf.map(schemaSummary).join(' | ') + ')';
        if (schema.type) return schema.type + (schema.format ? '<' + schema.format + '>' : '');
        return 'any';
      }
      async function main() {
        const response = await fetch(document.body.dataset.openapiPath);
        if (!response.ok) throw new Error('Failed to load OpenAPI spec: ' + response.status);
        const spec = await response.json();
        const info = spec.info || {};
        const title = info.title || document.title;
        document.title = title;
        document.getElementById('heading').textContent = title;
        document.getElementById('version').textContent = info.version ? 'v' + info.version : '';
        if (info.description) document.getElementById('meta').append(el('p', 'desc', info.description));
        const groups = new Map();
        for (const [path, ops] of Object.entries(spec.paths || {})) {
          for (const method of methods) {
            const op = ops[method];
            if (!op || typeof op !== 'object') continue;
            const tag = (op.tags && op.tags[0]) || 'default';
            if (!groups.has(tag)) groups.set(tag, []);
            groups.get(tag).push({ path, method, op });
          }
        }
        root.textContent = '';
        for (const [tag, ops] of groups) {
          const section = el('section', 'group');
          section.append(el('h2', null, tag));
          for (const { path, method, op } of ops) {
            const card = el('article', 'op');
            const head = el('div', 'op-head');
            head.append(el('span', 'method m-' + method, method.toUpperCase()));
            head.append(el('code', 'path', path));
            if (op.summary) head.append(el('span', 'summary', op.summary));
            if (op.deprecated) head.append(el('span', 'deprecated', 'deprecated'));
            card.append(head);
            if (op.description) card.append(el('p', 'desc', op.description));
            const params = op.parameters || [];
            if (params.length) {
              const box = el('details');
              box.open = true;
              box.append(el('summary', null, 'Parameters'));
              const list = el('ul');
              for (const p of params) {
                list.append(el('li', null, p.name + ' (' + p.in + (p.required ? ', required' : '') + '): ' + schemaSummary(p.schema)));
              }
              box.append(list);
              card.append(box);
            }
            if (op.requestBody) {
              const box = el('details');
              box.append(el('summary', null, 'Request body'));
              box.append(el('pre', null, JSON.stringify(op.requestBody, null, 2)));
              card.append(box);
            }
            const responses = op.responses || {};
            const resBox = el('details');
            resBox.open = true;
            resBox.append(el('summary', null, 'Responses'));
            for (const [status, r] of Object.entries(responses)) {
              const row = el('div', 'resp');
              row.append(el('span', 'status', status));
              let text = (r && r.description) || '';
              const schema = r && r.content && r.content['application/json'] && r.content['application/json'].schema;
              if (schema) text += ' \u2014 ' + schemaSummary(schema);
              row.append(el('span', null, text));
              resBox.append(row);
            }
            card.append(resBox);
            section.append(card);
          }
          root.append(section);
        }
        const schemas = (spec.components && spec.components.schemas) || {};
        const names = Object.keys(schemas);
        if (names.length) {
          const section = el('section', 'group');
          section.append(el('h2', null, 'Schemas'));
          for (const name of names) {
            const box = el('details');
            box.append(el('summary', null, name));
            box.append(el('pre', null, JSON.stringify(schemas[name], null, 2)));
            section.append(box);
          }
          root.append(section);
        }
      }
      main().catch((error) => {
        root.textContent = '';
        root.append(el('div', 'error', String(error && error.message ? error.message : error)));
      });
    </script>
  </body>
</html>"##;
