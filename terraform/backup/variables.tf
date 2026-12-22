variable "name" {
  type        = string
  description = "Application name, as in `backup::Spec`'s `app`. Prefixes the bucket and role names and names the Roles Anywhere profile."

  validation {
    condition     = can(regex("^[a-z0-9][a-z0-9-]*$", var.name))
    error_message = "name must be lowercase letters, digits and hyphens, since it begins a bucket name."
  }
}

variable "transition_to_ia_days" {
  type        = number
  default     = null
  description = "Move each backup to Infrequent Access after this many days. Null keeps every backup in Standard. Lifecycle leaves objects under 128 KB where they are."

  validation {
    condition     = var.transition_to_ia_days == null ? true : var.transition_to_ia_days >= 30 && var.transition_to_ia_days < 548
    error_message = "transition_to_ia_days must be at least 30, S3's minimum for this transition, and before backups expire at 548."
  }
}
