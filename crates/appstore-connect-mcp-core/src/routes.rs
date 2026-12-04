//! Сопоставление конкретного пути запроса с шаблонами операций спецификации.
//!
//! Нужен `api_request`: уровень доступа произвольного запроса определяется по операции,
//! которой он соответствует (в том числе по исключённым операциям — их вызывают именно
//! через `api_request`). Сопоставление намеренно широкое, чтобы запрос нельзя было провести
//! по более низкому уровню, записав путь иначе:
//!
//! - сегменты пути сравниваются после percent-декодирования, до трёх раундов (`%61pps` и
//!   `%2561pps` — это `apps`): если что-то между нами и API раскодирует путь повторно, он
//!   всё равно совпадёт со своей операцией;
//! - литералы сравниваются без учёта регистра;
//! - параметр шаблона (`{id}`) совпадает с любым непустым сегментом;
//! - завершающий `/` не учитывается;
//! - версия API сравнивается точно: `/v1/…` и `/v2/…` — разные операции.
//!
//! Если запросу соответствует несколько операций, берётся наибольший уровень доступа.
//! Если ни одной — уровень по методу: `GET` — чтение, `DELETE` — удаление, остальные —
//! запись.
//!
//! Кроме того, путь сравнивается в том виде, к которому его может привести сервер API на
//! Java ([`normalized_segments`]: раскодированные `/` и `\`, отрезанные параметры сегмента
//! после `;`, пробелы, завершающие точки, суффиксы сегментов вроде `.json`).
//! Совпадение в таком виде повышает уровень запроса, а путь, который совпал с операцией
//! только так, или неизвестный путь с подозрительными сегментами ([`suspicious_segment`])
//! отклоняется: уровень такого запроса проверить нельзя. Раскодированный `;` отклоняется в
//! любом пути.

use appstore_connect_api::path::{decoded_variants, normalized_segments};
use appstore_connect_api::spec::{
    AccessLevel, ExcludedOperationDef, HttpMethod, OperationDef, excluded_operations, operations,
};

/// Операция спецификации, которой соответствует запрос.
#[derive(Debug, Clone, Copy)]
pub enum RouteMatch {
    Operation(&'static OperationDef),
    Excluded(&'static ExcludedOperationDef),
}

impl RouteMatch {
    pub fn access(&self) -> AccessLevel {
        match self {
            Self::Operation(op) => op.access,
            Self::Excluded(op) => op.access,
        }
    }

    pub fn path(&self) -> &'static str {
        match self {
            Self::Operation(op) => op.path,
            Self::Excluded(op) => op.path,
        }
    }

    /// Число параметров в шаблоне: чем меньше, тем точнее совпадение.
    fn params(&self) -> usize {
        self.path().matches('{').count()
    }
}

/// Уровень доступа запроса и самая точная операция, которой он соответствует.
#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub access: AccessLevel,
    /// Самое точное совпадение (меньше всего параметров); `None` — путь неизвестен.
    pub matched: Option<RouteMatch>,
}

/// Все операции (и исключённые), которым соответствует запрос `method path` (в любом
/// раунде percent-декодирования). `path` — относительный путь без query.
pub fn match_route(method: HttpMethod, path: &str) -> Vec<RouteMatch> {
    match_views(method, &decoded_views(path))
}

/// Уровень доступа запроса (см. описание модуля). `Err` — текст для агента: путь
/// отклоняется, потому что API может привести его к другой операции.
pub fn route(method: HttpMethod, path: &str) -> Result<Route, String> {
    if let Some(segment) = raw_segments(path)
        .into_iter()
        .find(|segment| decoded_variants(segment).iter().any(|v| v.contains(';')))
    {
        return Err(format!(
            "`{} {path}`: the path segment `{segment}` contains an encoded `;`. The API may cut \
             a path segment at `;`, so the access level of this request cannot be checked; \
             remove it from the path",
            method.as_str()
        ));
    }
    let found = match_route(method, path);
    let normalized = match_views(method, &normalized_views(path));
    if found.is_empty() {
        if let Some(op) = normalized.first() {
            return Err(format!(
                "`{} {path}` does not match any operation as written, but the API may read it \
                 as `{} {}` (after decoding, cutting `;…`, spaces, trailing dots or a suffix \
                 like `.json`). Write the path of the operation exactly",
                method.as_str(),
                method.as_str(),
                op.path()
            ));
        }
        if let Some(segment) = raw_segments(path)
            .into_iter()
            .find(|segment| suspicious_segment(segment))
        {
            return Err(format!(
                "`{} {path}` does not match any known operation, and its segment `{segment}` \
                 has an encoded `/`, `\\`, `%`, `;` or whitespace or ends with `.` or a space: \
                 the API may read such a path as another operation, so its access level cannot \
                 be checked. Write the path without these characters; `api_search` finds the \
                 operation you need",
                method.as_str()
            ));
        }
    }
    let access = found
        .iter()
        .chain(&normalized)
        .map(RouteMatch::access)
        .max()
        .unwrap_or_else(|| access_by_method(method));
    Ok(Route {
        access,
        matched: found.first().copied(),
    })
}

/// Уровень доступа по методу, когда путь не совпал ни с одной операцией.
pub fn access_by_method(method: HttpMethod) -> AccessLevel {
    match method {
        HttpMethod::Get => AccessLevel::Read,
        HttpMethod::Delete => AccessLevel::Destructive,
        HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch => AccessLevel::Write,
    }
}

/// Сегмент неизвестного пути, который API может прочитать иначе, чем мы: в раскодированном
/// виде есть `/`, `\`, `%` (двойное кодирование), `;` или пробельный символ, или сегмент
/// кончается на `.` или пробел.
pub fn suspicious_segment(segment: &str) -> bool {
    let variants = decoded_variants(segment);
    variants.iter().skip(1).any(|value| {
        value.contains(['/', '\\', '%', ';']) || value.chars().any(char::is_whitespace)
    }) || variants
        .iter()
        .any(|value| value.ends_with('.') || value.ends_with(char::is_whitespace))
}

fn match_views(method: HttpMethod, views: &[Vec<String>]) -> Vec<RouteMatch> {
    let mut found = Vec::new();
    for op in operations() {
        if op.method == method && views.iter().any(|view| matches(op.path, view)) {
            found.push(RouteMatch::Operation(op));
        }
    }
    for op in excluded_operations() {
        if op.method == method && views.iter().any(|view| matches(op.path, view)) {
            found.push(RouteMatch::Excluded(op));
        }
    }
    found.sort_by_key(RouteMatch::params);
    found
}

/// Сегменты пути как есть, без `/` в начале и пустого последнего.
fn raw_segments(path: &str) -> Vec<&str> {
    let trimmed = path.trim_start_matches('/');
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    trimmed.split('/').collect()
}

/// Варианты пути по раундам percent-декодирования (сегмент, который раскодировался быстрее,
/// остаётся в последнем виде), в нижнем регистре.
fn decoded_views(path: &str) -> Vec<Vec<String>> {
    let segments: Vec<Vec<String>> = raw_segments(path)
        .into_iter()
        .map(decoded_variants)
        .collect();
    let rounds = segments.iter().map(Vec::len).max().unwrap_or(1);
    let mut views: Vec<Vec<String>> = Vec::with_capacity(rounds);
    for round in 0..rounds {
        let view: Vec<String> = segments
            .iter()
            .map(|variants| {
                variants
                    .get(round)
                    .or(variants.last())
                    .map(|value| value.to_lowercase())
                    .unwrap_or_default()
            })
            .collect();
        if !views.contains(&view) {
            views.push(view);
        }
    }
    views
}

/// Путь в виде, к которому его может привести сервер API, и тот же путь без суффиксов
/// сегментов (`reviewSubmissions.json`: сопоставление по суффиксу в старых Spring и Rails).
fn normalized_views(path: &str) -> Vec<Vec<String>> {
    let view = normalized_segments(path);
    let stripped: Vec<String> = view
        .iter()
        .map(|segment| match segment.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.trim_end_matches('.').to_string(),
            _ => segment.clone(),
        })
        .collect();
    if stripped == view {
        vec![view]
    } else {
        vec![view, stripped]
    }
}

fn matches(template: &str, segments: &[String]) -> bool {
    let parts: Vec<&str> = template.trim_start_matches('/').split('/').collect();
    parts.len() == segments.len()
        && parts.iter().zip(segments).all(|(part, segment)| {
            if part.starts_with('{') && part.ends_with('}') {
                !segment.is_empty()
            } else {
                part.eq_ignore_ascii_case(segment)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_operations_and_excluded() {
        let found = match_route(HttpMethod::Get, "/v1/apps/123");
        assert!(
            found
                .iter()
                .any(|m| matches!(m, RouteMatch::Operation(op) if op.tool_name == "get_app"))
        );
        let route = route(HttpMethod::Get, "/v1/apps/123").unwrap();
        assert_eq!(route.access, AccessLevel::Read);
        assert!(
            matches!(route.matched, Some(RouteMatch::Operation(op)) if op.tool_name == "get_app")
        );

        // Исключённая операция (чтение связи) тоже находится.
        let route = super::route(
            HttpMethod::Get,
            "/v1/appCategories/GAMES/relationships/subcategories",
        )
        .unwrap();
        assert!(
            matches!(route.matched, Some(RouteMatch::Excluded(_))),
            "{route:?}"
        );
    }

    #[test]
    fn spelling_does_not_lower_the_access_level() {
        let delete = operations()
            .iter()
            .find(|op| op.access == AccessLevel::Destructive && op.method == HttpMethod::Delete)
            .unwrap();
        let concrete = delete.path.replace("{id}", "42");
        let variants = [
            concrete.clone(),
            concrete.to_uppercase().replacen("/V", "/v", 1),
            format!("{concrete}/"),
            concrete.replacen('a', "%61", 1),
        ];
        for path in variants {
            assert_eq!(
                route(HttpMethod::Delete, &path).unwrap().access,
                AccessLevel::Destructive,
                "{path}"
            );
        }
    }

    #[test]
    fn unknown_paths_use_the_method() {
        assert_eq!(
            route(HttpMethod::Get, "/v1/nothing").unwrap().access,
            AccessLevel::Read
        );
        assert_eq!(
            route(HttpMethod::Post, "/v1/nothing").unwrap().access,
            AccessLevel::Write
        );
        assert_eq!(
            route(HttpMethod::Patch, "/v1/nothing").unwrap().access,
            AccessLevel::Write
        );
        assert_eq!(
            route(HttpMethod::Delete, "/v1/nothing").unwrap().access,
            AccessLevel::Destructive
        );
        assert!(
            route(HttpMethod::Get, "/v1/nothing")
                .unwrap()
                .matched
                .is_none()
        );
        // Версия сравнивается точно.
        assert!(
            route(HttpMethod::Get, "/v9/apps/1")
                .unwrap()
                .matched
                .is_none()
        );
    }

    #[test]
    fn every_operation_matches_itself() {
        for op in operations() {
            let concrete = op.path.replace('{', "x").replace('}', "");
            let route = route(op.method, &concrete).unwrap();
            assert!(route.access >= op.access, "{}", op.tool_name);
            assert!(route.matched.is_some(), "{}", op.tool_name);
        }
    }

    fn access(method: HttpMethod, path: &str) -> AccessLevel {
        match route(method, path) {
            Ok(route) => route.access,
            Err(err) => panic!("{path}: {err}"),
        }
    }

    #[test]
    fn multiple_decoding_does_not_lower_the_access_level() {
        // Сопоставление раскодирует сегмент до трёх раз.
        for path in [
            "/v1/betaGroups/1/relationships/betaTesters",
            "/v1/betaGroup%73/1/relationships/betaTesters",
            "/v1/betaGroup%2573/1/relationships/betaTesters",
            "/v1/betaGroup%252573/1/relationships/betaTesters",
            "/v1/betaGroups/1/relationships/betaTester%2573",
        ] {
            assert_eq!(
                access(HttpMethod::Post, path),
                AccessLevel::Destructive,
                "{path}"
            );
        }
    }

    #[test]
    fn normalized_paths_do_not_lower_the_access_level() {
        // Путь, который API на Java приведёт к операции удаления, отклоняется: так его уровень
        // не проверить.
        for path in [
            "/v1/reviewSubmissions%3B",
            "/v1/reviewSubmissions%253Bx=1",
            "/v1/reviewSubmissions%20",
            "/v1/reviewSubmissions%09",
            "/v1/reviewSubmissions.",
            "/v1/reviewSubmissions.json",
            "/v1/review%2509Submissions",
            "/v1/betaGroups.json/1/relationships/betaTesters",
            "/v1/betaGroups%2F1/relationships/betaTesters",
            "/v1/betaGroups/1%2Frelationships/betaTesters",
            "/v1/betaGroups/1/relationships%5CbetaTesters",
        ] {
            let result = route(HttpMethod::Post, path);
            assert!(result.is_err(), "{path}: {result:?}");
        }
        // Раскодированный `;` отклоняется и в пути, совпавшем с операцией.
        assert!(route(HttpMethod::Get, "/v1/apps/1%3B").is_err());
        // Неизвестный путь с подозрительным сегментом.
        for path in [
            "/v1/nothing%20",
            "/v1/nothing.",
            "/v1/nothing%2Fx",
            "/v1/nothing%255Cx",
            "/v1/nothing%2520",
            "/v1/no%09thing",
        ] {
            let result = route(HttpMethod::Post, path);
            assert!(result.is_err(), "{path}: {result:?}");
        }
        // Обычные пути и значения параметров с такими символами не ломаются.
        assert_eq!(access(HttpMethod::Get, "/v1/apps/1%20x"), AccessLevel::Read);
        assert_eq!(
            access(HttpMethod::Get, "/v1/bundleIds/com.example.app"),
            AccessLevel::Read
        );
        assert_eq!(
            access(HttpMethod::Post, "/v1/reviewSubmissions"),
            AccessLevel::Destructive
        );
        assert_eq!(
            access(HttpMethod::Post, "/v1/nothing.x"),
            AccessLevel::Write
        );
    }
}
