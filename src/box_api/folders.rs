use anyhow::{Context, Result};
use reqwest::Method;

use super::client::BoxClient;
use super::types::{BoxFolder, BoxItem, CreateFolderRequest, FolderItems, ParentRef};

/// Fields to request for folder item listings.
const ITEM_FIELDS: &str = "type,id,name,etag,size,sha1,modified_at,content_modified_at,parent";

impl BoxClient {
    /// List all items in a folder, handling pagination automatically.
    /// Returns all files and subfolders (not recursive — one level only).
    pub async fn list_folder_items(&self, folder_id: &str) -> Result<Vec<BoxItem>> {
        let mut all_items = Vec::new();
        let mut marker: Option<String> = None;
        let limit = "1000";

        loop {
            let mut params = vec![
                ("fields", ITEM_FIELDS),
                ("limit", limit),
                ("usemarker", "true"),
            ];
            if let Some(ref m) = marker {
                params.push(("marker", m.as_str()));
            }

            let resp = self
                .api_request(Method::GET, &format!("/folders/{folder_id}/items"))
                .query(&params)
                .send()
                .await
                .with_context(|| format!("Failed to list folder {folder_id}"))?;

            let page: FolderItems = resp
                .json()
                .await
                .context("Failed to parse folder items response")?;

            all_items.extend(page.entries);

            match page.next_marker {
                Some(ref m) if !m.is_empty() => marker = Some(m.clone()),
                _ => break,
            }
        }

        Ok(all_items)
    }

    /// Create a new folder.
    pub async fn create_folder(&self, name: &str, parent_id: &str) -> Result<BoxFolder> {
        let body = CreateFolderRequest {
            name: name.to_string(),
            parent: ParentRef {
                id: parent_id.to_string(),
            },
        };

        let resp = self
            .api_request(Method::POST, "/folders")
            .json(&body)
            .send()
            .await
            .with_context(|| format!("Failed to create folder {name} in {parent_id}"))?;

        if resp.status() == reqwest::StatusCode::CONFLICT {
            anyhow::bail!("Folder '{name}' already exists in parent {parent_id}");
        }

        resp.json()
            .await
            .context("Failed to parse create folder response")
    }

    /// GET /folders/{id}?fields=id,name — returns folder metadata.
    pub async fn get_folder_info(&self, folder_id: &str) -> Result<BoxFolder> {
        let resp = self
            .api_request(Method::GET, &format!("/folders/{folder_id}"))
            .query(&[("fields", "id,name,type,etag,parent,item_status")])
            .send()
            .await
            .with_context(|| format!("Failed to get folder info for {folder_id}"))?;

        resp.json()
            .await
            .with_context(|| format!("Failed to parse folder info for {folder_id}"))
    }

    /// Delete an empty folder. Box refuses a folder that still holds items
    /// (error code `folder_not_empty`); boxyncd never deletes a folder
    /// together with its content.
    pub async fn delete_folder(&self, folder_id: &str, etag: Option<&str>) -> Result<()> {
        let mut req = self.api_request(Method::DELETE, &format!("/folders/{folder_id}"));
        if let Some(etag) = etag {
            req = req.header("if-match", etag);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("Failed to delete folder {folder_id}"))?;

        let status = resp.status();
        let body = if status.is_success() {
            String::new()
        } else {
            resp.text().await.unwrap_or_default()
        };
        super::client::delete_outcome(
            status,
            &body,
            &format!("Folder {folder_id} was modified (etag mismatch)"),
        )
    }
}
